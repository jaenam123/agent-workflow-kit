use super::{hooks, runtime, Change, Entry, Kind, Manifest, Roots};
use crate::files;
use anyhow::{ensure, Context, Result};
use serde::{de::IgnoredAny, Deserialize};
use serde_json::{json, Value};
use std::{
    env,
    ops::Range,
    path::{Path, PathBuf},
};

pub(super) const KEY: &str = ".t3/userdata/settings.json";
const SCRIPTS: &str = "defaultProjectScripts";
const ID: &str = "wf-worker-panel";
const BOM: &[u8] = b"\xef\xbb\xbf";

pub(crate) fn configured(home: &Path) -> Result<PathBuf> {
    let root = env::var_os("T3CODE_HOME")
        .filter(|s| !s.is_empty())
        .map_or_else(|| home.join(".t3"), PathBuf::from);
    Ok(std::path::absolute(root)?)
}

/// T3 Code executable names, most likely first. The beta installer names it
/// "T3 Code (Beta).exe". wf t3 also matches running processes against this list.
pub(crate) const EXE_NAMES: [&str; 3] = ["T3 Code (Beta).exe", "T3 Code.exe", "t3code.exe"];

/// The per-user install directory, %LOCALAPPDATA%\Programs\t3code.
pub(crate) fn install_dir() -> Option<PathBuf> {
    env::var_os("LOCALAPPDATA")
        .filter(|s| !s.is_empty())
        .map(|local| Path::new(&local).join("Programs").join("t3code"))
}

fn detected(root: &Path) -> bool {
    root.is_dir()
        || install_dir().is_some_and(|dir| EXE_NAMES.iter().any(|name| dir.join(name).is_file()))
}

fn panel_binary(home: &Path, roots: &Roots) -> Result<PathBuf> {
    roots.path(
        home,
        &format!(".wf/bin/{}", runtime::binary("worker-panel-web")),
    )
}

fn script(binary: &Path) -> Result<(Value, Value)> {
    let path = binary.to_str().context("non-UTF-8 panel path")?;
    ensure!(
        !hooks::unsafe_shell_arg(path, false),
        "panel path contains shell expansion characters"
    );
    // PowerShell also treats U+2018..U+201B as single quotes and U+201C..U+201E as
    // double quotes, so those force the quoted form too.
    const SINGLE_QUOTES: [char; 5] = ['\'', '\u{2018}', '\u{2019}', '\u{201A}', '\u{201B}'];
    let command = if path.contains(char::is_whitespace)
        || path.contains([
            '\'', '"', '&', '(', ')', '@', '^', '%', '!', ';', ',', '=', '<', '>', '|', '$', '`',
            '{', '}', '[', ']', '#', '\u{2018}', '\u{2019}', '\u{201A}', '\u{201B}', '\u{201C}',
            '\u{201D}', '\u{201E}',
        ]) {
        // Inside a single-quoted PowerShell string, any single-quote character is
        // escaped by doubling it.
        let mut quoted = String::with_capacity(path.len() + 2);
        for c in path.chars() {
            quoted.push(c);
            if SINGLE_QUOTES.contains(&c) {
                quoted.push(c);
            }
        }
        format!("& '{quoted}' open")
    } else {
        format!("{path} open")
    };
    let current = json!({
        "id": ID, "name": "Worker panel", "command": command,
        "icon": "configure", "runOnWorktreeCreate": false
    });
    let mut legacy = current.clone();
    legacy["command"] = format!("\"{path}\" open").into();
    Ok((current, legacy))
}

fn settings(bytes: &[u8]) -> Result<Value> {
    let value = hooks::parse(bytes).context("invalid T3 settings.json")?;
    ensure!(
        value.get(SCRIPTS).is_none_or(Value::is_array),
        "T3 {SCRIPTS} must be an array"
    );
    Ok(value)
}

fn scripts(value: &Value) -> &[Value] {
    value[SCRIPTS].as_array().map_or(&[], Vec::as_slice)
}

fn matching(value: &Value) -> Result<Option<usize>> {
    let mut indices = scripts(value)
        .iter()
        .enumerate()
        .filter(|(_, v)| v.get("id").and_then(Value::as_str) == Some(ID))
        .map(|(i, _)| i);
    let first = indices.next();
    ensure!(indices.next().is_none(), "duplicate T3 {ID} entries");
    Ok(first)
}

// Locate members of an already validated JSON container. Splicing their byte ranges
// keeps neighboring settings, including number literals, key order and BOM, verbatim.
struct Member {
    key: Option<String>,
    range: Range<usize>,
    value_start: usize,
}

fn token<'a, T: Deserialize<'a>>(bytes: &'a [u8], at: usize) -> Result<(T, usize)> {
    let mut stream = serde_json::Deserializer::from_slice(&bytes[at..]).into_iter::<T>();
    let value = stream.next().context("missing JSON value")??;
    Ok((value, at + stream.byte_offset()))
}

fn skip_space(bytes: &[u8], mut at: usize) -> usize {
    while bytes.get(at).is_some_and(u8::is_ascii_whitespace) {
        at += 1;
    }
    at
}

fn members(bytes: &[u8], open: usize) -> Result<Vec<Member>> {
    let object = bytes[open] == b'{';
    let mut items = Vec::new();
    let mut start = skip_space(bytes, open + 1);
    while !matches!(bytes[start], b'}' | b']') {
        let (key, value_start) = if object {
            let (key, end) = token::<String>(bytes, start)?;
            (Some(key), skip_space(bytes, skip_space(bytes, end) + 1))
        } else {
            (None, start)
        };
        let (_, end) = token::<IgnoredAny>(bytes, value_start)?;
        items.push(Member {
            key,
            range: start..end,
            value_start,
        });
        let next = skip_space(bytes, end);
        if bytes[next] != b',' {
            break;
        }
        start = skip_space(bytes, next + 1);
    }
    Ok(items)
}

fn fields(bytes: &[u8]) -> Result<(usize, Vec<Member>)> {
    let start = skip_space(bytes, if bytes.starts_with(BOM) { BOM.len() } else { 0 });
    Ok((start, members(bytes, start)?))
}

fn script_range(bytes: &[u8], i: usize) -> Result<Range<usize>> {
    let (_, fields) = fields(bytes)?;
    let array = fields
        .iter()
        .find(|f| f.key.as_deref() == Some(SCRIPTS))
        .context("missing scripts field")?;
    Ok(members(bytes, array.value_start)?[i].range.clone())
}

fn append(bytes: &mut Vec<u8>, open: usize, items: &[Member], mut data: Vec<u8>) {
    let at = if let Some(last) = items.last() {
        data.insert(0, b',');
        last.range.end
    } else {
        open + 1
    };
    bytes.splice(at..at, data);
}

fn remove(bytes: &mut Vec<u8>, items: &[Member], i: usize) {
    let mut range = items[i].range.clone();
    if i > 0 {
        range.start = items[i - 1].range.end;
    } else if let Some(next) = items.get(1) {
        range.end = next.range.start;
    }
    bytes.drain(range);
}

pub(super) fn install(
    home: &Path,
    m: &mut Manifest,
    plan: &mut Vec<Change>,
    force: bool,
    dry: bool,
) -> Result<()> {
    let root = configured(home)?;
    let path = root.join("userdata").join("settings.json");
    if !detected(&root) && !force && !m.entries.contains_key(KEY) {
        println!(
            "T3 not found: skipping the Worker panel action in {} (use --force to create it)",
            path.display()
        );
        return Ok(());
    }
    install_at(home, m, plan, root, dry)
        .with_context(|| format!("skipping T3 settings at {}", path.display()))
}

fn install_at(
    home: &Path,
    m: &mut Manifest,
    plan: &mut Vec<Change>,
    root: PathBuf,
    dry: bool,
) -> Result<()> {
    ensure!(
        !m.entries.contains_key(KEY) || m.roots.t3code.as_ref() == Some(&root),
        "T3CODE_HOME changed; uninstall the recorded T3 layer before moving it"
    );
    let mut roots = m.roots.clone();
    roots.t3code = Some(root);
    roots.validate(home)?;
    let path = roots.path(home, KEY)?;
    let before = files::read(&path)?;
    let mut bytes = before.clone().unwrap_or_else(|| b"{}\n".to_vec());
    let value = settings(&bytes)?;
    let (expected, legacy) = script(&panel_binary(home, &roots)?)?;
    if let Some(i) = matching(&value)? {
        let action = &scripts(&value)[i];
        if *action == legacy {
            let range = script_range(&bytes, i)?;
            bytes.splice(range, serde_json::to_vec(&expected)?);
        } else {
            ensure!(
                *action == expected,
                "keeping modified or conflicting T3 {ID}"
            );
            if m.entries.contains_key(KEY) {
                return Ok(());
            }
        }
    } else {
        ensure!(
            !m.entries.contains_key(KEY),
            "recorded T3 {ID} is missing; uninstall the T3 layer before reinstalling"
        );
        let (open, fields) = fields(&bytes)?;
        if let Some(field) = fields.iter().find(|f| f.key.as_deref() == Some(SCRIPTS)) {
            let items = members(&bytes, field.value_start)?;
            append(
                &mut bytes,
                field.value_start,
                &items,
                serde_json::to_vec(&expected)?,
            );
        } else {
            let data = format!("\"{SCRIPTS}\":[{expected}]");
            append(&mut bytes, open, &fields, data.into_bytes());
        }
    }
    if dry {
        println!("would ensure {SCRIPTS} contains {ID} in {}", path.display());
    }
    m.roots = roots;
    let managed = m.entries.contains_key(KEY);
    let entry = m.entries.entry(KEY.into()).or_insert_with(|| {
        let mut entry = Entry::new(Kind::T3Settings);
        entry.created = before.is_none();
        entry.targets.insert("t3code".into());
        entry
    });
    // Only advance the whole-file restoration baseline if it was still clean.
    // Otherwise uninstall must merge around edits made before the upgrade.
    if !managed
        || before
            .as_deref()
            .is_some_and(|b| files::hash(b) == entry.sha256)
    {
        entry.sha256 = files::hash(&bytes);
    }
    let save = !managed && before.is_some();
    Change::push(plan, KEY, before, Some(bytes), save);
    Ok(())
}

pub(super) fn uninstall(
    home: &Path,
    roots: &Roots,
    entry: &Entry,
    before: Option<&[u8]>,
) -> Result<Option<Vec<u8>>> {
    let Some(bytes) = before else { return Ok(None) };
    let value = settings(bytes)?;
    let Some(i) = matching(&value)? else {
        eprintln!("warning: T3 {ID} already absent or renamed");
        return Ok(Some(bytes.to_vec()));
    };
    let (current, legacy) = script(&panel_binary(home, roots)?)?;
    let action = &scripts(&value)[i];
    ensure!(
        *action == current || *action == legacy,
        "keeping modified T3 {ID}"
    );
    let original = entry.original(home)?;
    if files::hash(bytes) == entry.sha256 {
        return Ok(original);
    }
    let prior = original.as_deref().map(settings).transpose()?;
    if let (Some(prior), Some(original)) = (&prior, &original) {
        if let Some(j) = matching(prior)? {
            let mut after = bytes.to_vec();
            if scripts(prior)[j] != *action {
                after.splice(
                    script_range(bytes, i)?,
                    original[script_range(original, j)?].iter().copied(),
                );
            }
            return Ok(Some(after));
        }
    }
    let (_, fields) = fields(bytes)?;
    let field = fields
        .iter()
        .position(|f| f.key.as_deref() == Some(SCRIPTS))
        .context("missing scripts field")?;
    let mut after = bytes.to_vec();
    if scripts(&value).len() == 1 && prior.as_ref().and_then(|v| v.get(SCRIPTS)).is_none() {
        if entry.created && fields.len() == 1 {
            return Ok(None);
        }
        remove(&mut after, &fields, field);
    } else {
        remove(&mut after, &members(bytes, fields[field].value_start)?, i);
    }
    Ok(Some(after))
}

pub(super) fn status(home: &Path, m: &Manifest) -> Result<&'static str> {
    if !m.entries.contains_key(KEY) {
        return Ok(if detected(&configured(home)?) {
            "missing"
        } else {
            "T3 not found"
        });
    }
    let Some(bytes) = files::read(&m.roots.path(home, KEY)?)? else {
        return Ok("missing");
    };
    let binary = panel_binary(home, &m.roots)?;
    let (current, legacy) = script(&binary)?;
    let Ok(value) = settings(&bytes) else {
        return Ok("modified");
    };
    Ok(match matching(&value) {
        Ok(None) => "missing",
        Ok(Some(i)) if scripts(&value)[i] == legacy => {
            // The old quoted command does not parse in PowerShell; reinstalling upgrades it.
            "installed (legacy command; rerun install)"
        }
        Ok(Some(i)) if scripts(&value)[i] == current => {
            if binary.is_file() {
                "installed"
            } else {
                "installed (panel binary missing)"
            }
        }
        _ => "modified",
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminal_command_handles_safe_quoted_and_refused_paths() {
        let bare = r"C:\tools\.wf\bin\worker-panel-web.exe";
        assert_eq!(
            script(Path::new(bare)).unwrap().0["command"],
            format!("{bare} open")
        );
        for c in " '&()@^;,=<>|{}[]#".chars() {
            let path = format!(r"C:\User{c}Name\worker-panel-web.exe");
            assert_eq!(
                script(Path::new(&path)).unwrap().0["command"],
                format!("& '{}' open", path.replace('\'', "''"))
            );
        }
        for c in ['"', '%', '!', '$', '`', '\r', '\n'] {
            assert!(script(Path::new(&format!(r"C:\User{c}Name\panel.exe"))).is_err());
        }
        // PowerShell reads typographic quotes as quotes: quote the path and double
        // single-quote characters.
        let path = "E:\\Data\\O\u{2019}Brien\\worker-panel-web.exe";
        assert_eq!(
            script(Path::new(path)).unwrap().0["command"],
            "& 'E:\\Data\\O\u{2019}\u{2019}Brien\\worker-panel-web.exe' open"
        );
        let path = "E:\\Data\\A\u{201C}B\\worker-panel-web.exe";
        assert_eq!(
            script(Path::new(path)).unwrap().0["command"],
            format!("& '{path}' open")
        );
    }
}
