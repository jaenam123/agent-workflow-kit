use super::*;
use std::ops::Range;

const KEY: &str = ".codex/config.toml";
const BEGIN: &str = "# wf:begin pipeline_workers";
const END: &str = "# wf:end";

fn table(v: &toml::Value) -> Option<&toml::Value> {
    v.get("mcp_servers")?.get("pipeline_workers")
}

fn range(s: &str) -> Result<Option<Range<usize>>> {
    let mut start = None;
    let mut range = None;
    let mut pos = 0;
    for line in s.split_inclusive('\n') {
        let next = pos + line.len();
        match line.trim_end_matches(['\n', '\r']) {
            BEGIN => {
                ensure!(
                    start.is_none() && range.is_none(),
                    "duplicate pipeline_workers marker"
                );
                start = Some(pos);
            }
            END => range = Some(start.take().context("unmatched wf:end")?..next),
            _ => (),
        }
        pos = next;
    }
    ensure!(start.is_none(), "unterminated pipeline_workers block");
    Ok(range)
}

fn parsed(s: &str) -> Result<toml::Value> {
    toml::from_str(s).context("config.toml could not be read with TOML 0.5; fix its syntax")
}

pub(super) fn remove(e: &Entry, s: &str) -> Result<Option<String>> {
    let current = parsed(s)?;
    let Some(mut r) = range(s)? else {
        ensure!(
            table(&current).is_none(),
            "pipeline_workers table has lost its ownership markers"
        );
        return Ok(None);
    };
    let part = &s[r.clone()];
    // An editor may re-save the file with CRLF line endings; that is not a content edit.
    let unchanged = e.block_sha256.as_ref() == Some(&files::hash(part.as_bytes()))
        || e.block_sha256.as_ref() == Some(&files::hash(part.replace("\r\n", "\n").as_bytes()));
    ensure!(
        unchanged && table(&parsed(part)?) == table(&current),
        "pipeline_workers block has user edits; reconcile config.toml first"
    );
    // Keep the line boundary when a user added following tables or comments.
    if e.separator && r.end == s.len() && r.start > 0 && s.as_bytes()[r.start - 1] == b'\n' {
        r.start -= 1;
        if r.start > 0 && s.as_bytes()[r.start - 1] == b'\r' {
            r.start -= 1;
        }
    }
    let mut rest = s.to_owned();
    rest.replace_range(r, "");
    ensure!(
        table(&parsed(&rest)?).is_none(),
        "foreign pipeline_workers table outside managed block"
    );
    Ok(Some(rest))
}

pub(super) fn install(
    repo: &Path,
    home: &Path,
    m: &mut Manifest,
    plan: &mut Vec<Change>,
) -> Result<()> {
    let before = files::read(&m.roots.path(home, KEY)?)?;
    let config = std::str::from_utf8(before.as_deref().unwrap_or_default())
        .context("config.toml must be UTF-8")
        .and_then(|s| Ok((s, parsed(s)?)));
    if let (Ok((s, _)), Some(entry)) = (&config, m.entries.get(KEY)) {
        if remove(entry, s)?.is_some() {
            return Ok(());
        }
        eprintln!("warning: re-adding absent pipeline_workers block");
    }
    let template = parsed(&fs::read_to_string(files::under(
        repo,
        "dist/codex/config.toml",
    )?)?)?;
    ensure!(table(&template).is_some(), "invalid Codex MCP template");
    let node = on_path("node").context("node missing from PATH; install Node 22 or later")?;
    let server = m.roots.path(home, runtime::SERVER)?;
    let mut block = format!(
        "{BEGIN}\n[mcp_servers.pipeline_workers]\ncommand = {}\nargs = [{}]\n",
        serde_json::to_string(&node)?,
        serde_json::to_string(&server)?
    );
    if let Some(wf) = &m.roots.workflow {
        block.push_str(&format!(
            "env = {{ WF_HOME = {} }}\n",
            serde_json::to_string(wf)?
        ));
    }
    block.push_str(END);
    block.push('\n');
    let (s, current) = config.with_context(|| {
        format!("Cannot safely update config.toml. Review its syntax and append this block manually:\n{block}")
    })?;
    let entry = m
        .entries
        .entry(KEY.into())
        .or_insert_with(|| Entry::new(Kind::CodexMcp));
    ensure!(range(s)?.is_none() && table(&current).is_none(),
        "config.toml already defines pipeline_workers outside an owned block; resolve the existing registration first");
    // Repairing a missing MCP block can leave our compaction line as the
    // sole content of a file wf originally created.
    if entry.compaction_added.is_none() || before.is_none() {
        entry.created = before.is_none();
    }
    entry.separator = !s.is_empty() && !s.ends_with('\n');
    let after = format!("{s}{}{block}", if entry.separator { "\n" } else { "" });
    ensure!(
        table(&parsed(&after)?) == table(&parsed(&block)?),
        "pipeline_workers block has conflicting context"
    );
    entry.block_sha256 = Some(files::hash(block.as_bytes()));
    entry.sha256 = files::hash(after.as_bytes());
    entry.targets.insert("codex".into());
    Change::push(plan, KEY, before, Some(after.into_bytes()), false);
    Ok(())
}
