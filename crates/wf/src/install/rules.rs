use super::Entry;
use crate::files;
use anyhow::{ensure, Context, Result};
use std::ops::Range;

const BEGIN: &[u8] = b"<!-- wf:begin -->";
const END: &[u8] = b"<!-- wf:end -->";

fn fence_line(line: &[u8]) -> Option<(u8, usize, &[u8])> {
    let indent = line.iter().take_while(|&&b| b == b' ').count();
    if indent > 3 {
        return None;
    }
    let rest = &line[indent..];
    let marker = *rest.first()?;
    if !matches!(marker, b'`' | b'~') {
        return None;
    }
    let count = rest.iter().take_while(|&&b| b == marker).count();
    (count >= 3).then(|| (marker, count, &rest[count..]))
}

pub(super) fn block(bytes: &[u8]) -> Result<Option<Range<usize>>> {
    ensure!(
        !bytes.starts_with(&[0xff, 0xfe])
            && !bytes.starts_with(&[0xfe, 0xff])
            && !bytes.contains(&0),
        "UTF-16 or NUL-containing rules file; convert it before editing"
    );
    let mut start = None;
    let mut range = None;
    let mut fence = None;
    let mut pos = 0;
    for line in bytes.split_inclusive(|b| *b == b'\n') {
        let offset = pos;
        pos += line.len();
        let content = line.strip_suffix(b"\n").unwrap_or(line);
        let content = content.strip_suffix(b"\r").unwrap_or(content);
        let (content, offset) = if offset == 0 && content.starts_with(b"\xef\xbb\xbf") {
            (&content[3..], 3)
        } else {
            (content, offset)
        };
        if let Some((marker, count, tail)) = fence_line(content) {
            match fence {
                Some((m, n))
                    if m == marker && count >= n && tail.iter().all(u8::is_ascii_whitespace) =>
                {
                    fence = None
                }
                None if marker != b'`' || !tail.contains(&marker) => fence = Some((marker, count)),
                _ => (),
            }
            continue;
        }
        if fence.is_some() {
            continue;
        }
        if content == BEGIN {
            ensure!(start.is_none(), "nested wf begin marker");
            ensure!(range.is_none(), "multiple live wf blocks at begin marker");
            start = Some(offset);
        } else if content == END {
            let begin = start.take().context("unpaired wf end marker")?;
            range = Some(begin..offset + END.len());
        }
    }
    ensure!(start.is_none(), "unpaired wf begin marker");
    Ok(range)
}

pub(super) fn matches(entry: &Entry, bytes: &[u8], range: Option<&Range<usize>>) -> bool {
    match (&entry.block_sha256, range) {
        (Some(expected), Some(r)) => files::hash(&bytes[r.clone()]) == *expected,
        _ => false,
    }
}

pub(super) fn render(
    old: &[u8],
    source: &[u8],
    prior: Option<&Entry>,
    force: bool,
) -> Result<(Vec<u8>, bool, String, bool)> {
    ensure!(
        block(source)?.is_none(),
        "rule source contains reserved wf markers"
    );
    let range = block(old)?;
    ensure!(
        prior.is_some() || range.is_none() || force,
        "unmanaged wf rules block; use --force to replace it"
    );
    let edited = prior.map_or(range.is_some(), |e| !matches(e, old, range.as_ref()));
    ensure!(
        !edited || force,
        "managed rules block changed or missing; use --force to replace it"
    );
    let append = range.is_none();
    let separator = if append {
        !old.is_empty() && !old.ends_with(b"\n")
    } else {
        prior.is_some_and(|e| e.separator)
    };
    let range = range.unwrap_or(old.len()..old.len());
    let mut bytes = old[..range.start].to_vec();
    if append && separator {
        bytes.push(b'\n');
    }
    let start = bytes.len();
    bytes.extend(BEGIN);
    bytes.push(b'\n');
    bytes.extend(source);
    if !source.ends_with(b"\n") {
        bytes.push(b'\n');
    }
    bytes.extend(END);
    let end = bytes.len();
    bytes.extend(&old[range.end..]);
    ensure!(
        block(&bytes)? == Some(start..end),
        "cannot place live wf markers inside an unclosed fence"
    );
    let digest = files::hash(&bytes[start..end]);
    Ok((bytes, separator, digest, edited))
}
