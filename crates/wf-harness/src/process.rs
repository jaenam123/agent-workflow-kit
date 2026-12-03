//! Read-only Windows process identity, accounting and TCP ownership.
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::ptr::{null_mut, read_unaligned};
use windows_sys::Win32::{
    Foundation::{
        ERROR_INSUFFICIENT_BUFFER, ERROR_NO_MORE_FILES, FILETIME, INVALID_HANDLE_VALUE,
        WAIT_OBJECT_0, WAIT_TIMEOUT,
    },
    NetworkManagement::IpHelper::*,
    Networking::WinSock::{AF_INET, AF_INET6},
    System::{Diagnostics::ToolHelp::*, Threading::*},
};

#[derive(Default, Clone, Copy, Serialize, Deserialize)]
pub(crate) struct Counters {
    pub start: u64,
    pub cpu: u64, // 100 ns ticks
    pub io: u64,
}
pub(crate) type Sample = HashMap<u32, Counters>;

fn ticks(t: FILETIME) -> u64 {
    (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime)
}

fn counters(pid: u32) -> io::Result<Counters> {
    unsafe {
        let raw = OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
            0,
            pid,
        );
        if raw.is_null() {
            return Err(io::Error::last_os_error());
        }
        let h = OwnedHandle::from_raw_handle(raw);
        let mut start = FILETIME::default();
        let mut exit = FILETIME::default();
        let mut kernel = FILETIME::default();
        let mut user = FILETIME::default();
        if GetProcessTimes(
            h.as_raw_handle(),
            &mut start,
            &mut exit,
            &mut kernel,
            &mut user,
        ) == 0
        {
            return Err(io::Error::last_os_error());
        }
        match WaitForSingleObject(h.as_raw_handle(), 0) {
            WAIT_TIMEOUT => {}
            WAIT_OBJECT_0 => return Err(io::ErrorKind::NotFound.into()),
            _ => return Err(io::Error::last_os_error()),
        }
        let mut io = IO_COUNTERS::default();
        if GetProcessIoCounters(h.as_raw_handle(), &mut io) == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Counters {
            start: ticks(start),
            cpu: ticks(user) + ticks(kernel),
            io: io
                .ReadTransferCount
                .saturating_add(io.WriteTransferCount)
                .saturating_add(io.OtherTransferCount),
        })
    }
}

fn unavailable(e: &io::Error) -> bool {
    e.raw_os_error() == Some(87)
        || matches!(
            e.kind(),
            io::ErrorKind::PermissionDenied | io::ErrorKind::NotFound
        )
}
fn identity(result: io::Result<Counters>) -> io::Result<Option<u64>> {
    match result {
        Ok(c) => Ok(Some(c.start)),
        Err(e) if unavailable(&e) => Ok(None),
        Err(e) => Err(e),
    }
}
pub fn process_start(pid: u32) -> io::Result<Option<u64>> {
    identity(counters(pid))
}
#[cfg(test)]
#[test]
fn denied_identity_is_a_nonmatch() {
    assert_eq!(
        identity(Err(io::Error::from_raw_os_error(5))).unwrap(),
        None
    );
    assert!(identity(Err(io::Error::other("unexpected"))).is_err());
}
pub(crate) fn tree(pid: u32, start: u64) -> io::Result<Sample> {
    let root = counters(pid)?;
    if root.start != start {
        return Err(io::Error::other("worker PID reused"));
    }
    let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
    unsafe {
        let raw = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if raw == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        let h = OwnedHandle::from_raw_handle(raw);
        let mut row = PROCESSENTRY32W {
            dwSize: size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        if Process32FirstW(h.as_raw_handle(), &mut row) == 0 {
            return Err(io::Error::last_os_error());
        }
        loop {
            children
                .entry(row.th32ParentProcessID)
                .or_default()
                .push(row.th32ProcessID);
            if Process32NextW(h.as_raw_handle(), &mut row) == 0 {
                let e = io::Error::last_os_error();
                if e.raw_os_error() != Some(ERROR_NO_MORE_FILES as i32) {
                    return Err(e);
                }
                break;
            }
        }
    }
    let mut result = HashMap::from([(pid, root)]);
    let mut stack = vec![(pid, start)];
    while let Some((parent, birth)) = stack.pop() {
        for child in children.remove(&parent).unwrap_or_default() {
            if result.contains_key(&child) {
                continue;
            }
            match counters(child) {
                Ok(c) if c.start >= birth => {
                    result.insert(child, c);
                    stack.push((child, c.start));
                }
                Ok(_) => {}
                Err(e) if unavailable(&e) => {}
                Err(e) => return Err(e),
            }
        }
    }
    Ok(result)
}

pub(crate) fn established() -> io::Result<HashSet<u32>> {
    let mut owners = HashSet::new();
    for family in [AF_INET, AF_INET6] {
        let mut size = 0;
        let mut buffer: Vec<u32> = Vec::new();
        loop {
            let dst = if buffer.is_empty() {
                null_mut()
            } else {
                buffer.as_mut_ptr().cast()
            };
            let rc = unsafe {
                GetExtendedTcpTable(dst, &mut size, 0, family.into(), TCP_TABLE_OWNER_PID_ALL, 0)
            };
            if rc == 0 {
                break;
            }
            if rc != ERROR_INSUFFICIENT_BUFFER {
                return Err(io::Error::from_raw_os_error(rc as i32));
            }
            buffer.resize((size as usize).div_ceil(4), 0);
        }
        let rows = buffer.first().copied().unwrap_or(0) as usize;
        let width = if family == AF_INET {
            size_of::<MIB_TCPROW_OWNER_PID>()
        } else {
            size_of::<MIB_TCP6ROW_OWNER_PID>()
        };
        if rows > buffer.len().saturating_sub(1) * 4 / width {
            return Err(io::Error::other("invalid TCP table size"));
        }
        for i in 0..rows {
            // Table starts with one DWORD count. Both owner-PID layouts have DWORD alignment.
            let ptr = unsafe { buffer.as_ptr().cast::<u8>().add(4 + i * width) };
            let (state, pid) = unsafe {
                if family == AF_INET {
                    let r: MIB_TCPROW_OWNER_PID = read_unaligned(ptr.cast());
                    (r.dwState, r.dwOwningPid)
                } else {
                    let r: MIB_TCP6ROW_OWNER_PID = read_unaligned(ptr.cast());
                    (r.dwState, r.dwOwningPid)
                }
            };
            if state == MIB_TCP_STATE_ESTAB as u32 {
                owners.insert(pid);
            }
        }
    }
    Ok(owners)
}
