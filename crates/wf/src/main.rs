mod build;
mod files;
mod inspect;
mod install;
#[cfg(test)]
#[path = "../tests/support/interrupted.rs"]
mod interrupted;
mod plugins;
mod preset;
mod t3;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand, ValueEnum};
use std::{env, path::PathBuf};

#[derive(Parser)]
#[command(
    name = "wf",
    version,
    about = "Render and install shared workflow definitions"
)]
struct Cli {
    #[arg(long, global = true)]
    home: Option<PathBuf>,
    #[arg(long, global = true, default_value = ".")]
    repo: PathBuf,
    #[command(subcommand)]
    command: Command,
}

#[derive(Clone, Copy, ValueEnum)]
enum Target {
    Claude,
    Codex,
    Antigravity,
    Both,
    T3code,
    /// Antigravity inside T3 Code: ~/.gemini rules and skills plus T3 profile registrations.
    T3Antigravity,
    All,
}
impl Target {
    fn names(self) -> &'static [&'static str] {
        match self {
            Self::Claude | Self::T3code => &["claude"],
            Self::Codex => &["codex"],
            Self::Antigravity => &["antigravity"],
            Self::T3Antigravity => &["t3-antigravity"],
            // Both Antigravity targets stay opt-in: `all` covers Claude, Codex and T3 Code only.
            Self::Both | Self::All => &["claude", "codex"],
        }
    }
    fn uninstall_names(self) -> &'static [&'static str] {
        match self {
            Self::T3code => &["t3code"],
            Self::All => &["claude", "codex", "t3code", "t3-antigravity"],
            _ => self.names(),
        }
    }
}

#[derive(Subcommand)]
enum Command {
    Build {
        #[arg(long, default_value = "dist")]
        out: PathBuf,
    },
    /// Regenerate the Claude, Codex and Antigravity plugin marketplaces.
    Plugins {
        /// Report differences without writing.
        #[arg(long)]
        check: bool,
    },
    Install {
        /// List individual backup paths.
        #[arg(long)]
        verbose: bool,
        #[arg(long = "tool", visible_alias = "target")]
        target: Target,
        /// Source for skills and the Claude worker panel (default for new installs: files).
        #[arg(long, value_enum)]
        content: Option<install::Content>,
        #[arg(long)]
        source: Option<PathBuf>,
        #[arg(long)]
        no_npm: bool,
        #[arg(long)]
        set_plugin_env: bool,
        /// Start the panel server at Windows sign-in.
        #[arg(long, conflicts_with = "no_panel_autostart")]
        panel_autostart: bool,
        /// Restore the previous sign-in setting if the installed value is unchanged.
        #[arg(long)]
        no_panel_autostart: bool,
        /// Add Worker Panel to the current user's Start menu.
        #[arg(long, conflicts_with = "no_panel_shortcut")]
        panel_shortcut: bool,
        /// Remove the installed Start-menu shortcut if its launch settings still match.
        #[arg(long)]
        no_panel_shortcut: bool,
        /// Skip or remove the owned T3 Code (Workflow Kit) Start-menu shortcut.
        #[arg(long)]
        no_t3_shortcut: bool,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        force: bool,
        #[arg(long)]
        preset: Option<String>,
        /// Install --tool antigravity and --tool t3-antigravity together, although a
        /// standalone Antigravity then loads the kit twice.
        #[arg(long)]
        allow_overlap: bool,
    },
    Uninstall {
        /// List individual backup paths.
        #[arg(long)]
        verbose: bool,
        /// After clean removal of all hosts, purge installer-owned state and ordinary backups.
        #[arg(long, conflicts_with = "force")]
        purge: bool,
        /// Confirm the additional purge deletions.
        #[arg(long, requires = "purge")]
        yes: bool,
        #[arg(long)]
        force: bool,
        #[arg(long = "tool", visible_alias = "target", default_value = "all")]
        target: Target,
        #[arg(long)]
        dry_run: bool,
    },
    Doctor,
    /// Reconcile an interrupted install transaction using its journal and backups.
    Recover {
        /// List possible leftovers and manual cleanup instructions.
        #[arg(long)]
        abandon: bool,
        /// Clear the journal after listing leftovers.
        #[arg(long, requires = "abandon")]
        yes: bool,
    },
    Backups {
        #[command(subcommand)]
        action: BackupCommand,
    },
    Scan {
        /// Scan Git's tracked files and unignored untracked files under each directory.
        #[arg(long)]
        tracked: bool,
        #[arg(long)]
        denylist: Option<PathBuf>,
        #[arg(required = true)]
        paths: Vec<PathBuf>,
    },
    Preset {
        #[command(subcommand)]
        action: PresetCommand,
    },
    /// T3 Code helpers.
    T3 {
        #[command(subcommand)]
        action: T3Command,
    },
    Freeze {
        #[arg(long)]
        absolute: bool,
        #[arg(required_unless_present = "check", conflicts_with = "check")]
        files: Vec<PathBuf>,
        #[arg(long, required_unless_present = "check", conflicts_with = "check")]
        out: Option<PathBuf>,
        #[arg(long)]
        check: Option<PathBuf>,
    },
}
#[derive(Subcommand)]
enum BackupCommand {
    List,
    Prune {
        #[arg(long, default_value_t = 5)]
        keep: usize,
    },
}

#[derive(Subcommand)]
enum T3Command {
    /// Print T3 Code's private Antigravity profile directory (read-only).
    LocateAntigravity,
    /// Start T3 Code detached with CLAUDE_CONFIG_DIR set; refuses while T3 runs.
    Launch {
        /// Claude configuration directory for T3 (default: <home>/.claude-t3).
        #[arg(long)]
        claude_config_dir: Option<PathBuf>,
        /// T3 Code executable (default: %LOCALAPPDATA%\Programs\t3code\T3 Code (Beta).exe).
        #[arg(long)]
        exe: Option<PathBuf>,
    },
}

#[derive(Subcommand)]
enum PresetCommand {
    List,
    Show {
        name: String,
    },
    Use {
        name: String,
        #[arg(long)]
        force: bool,
    },
}

fn run(cli: Cli) -> Result<u8> {
    let repo = cli.repo;
    let home = || {
        cli.home
            .clone()
            .or_else(|| {
                env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from)
            })
            .filter(|p| !p.as_os_str().is_empty())
            .context("home unavailable, pass --home")
            .and_then(|p| std::path::absolute(p).map_err(Into::into))
    };
    match cli.command {
        Command::Build { out } => build::write(&repo.join(out), &build::render(&repo)?)?,
        Command::Plugins { check } => return plugins::run(&repo, check),
        Command::Install {
            verbose,
            target,
            content,
            dry_run,
            force,
            preset,
            source,
            no_npm,
            set_plugin_env,
            panel_autostart,
            no_panel_autostart,
            panel_shortcut,
            no_panel_shortcut,
            no_t3_shortcut,
            allow_overlap,
        } => {
            return install::install(
                source.as_deref().unwrap_or(&repo),
                &home()?,
                target,
                install::Options {
                    verbose,
                    content,
                    dry: dry_run,
                    force,
                    chosen: preset.as_deref(),
                    no_npm,
                    set_plugin_env,
                    panel_autostart: if no_panel_autostart {
                        Some(false)
                    } else {
                        panel_autostart.then_some(true)
                    },
                    panel_shortcut: if no_panel_shortcut {
                        install::ShortcutRequest::Disable
                    } else if panel_shortcut {
                        install::ShortcutRequest::Enable
                    } else {
                        install::ShortcutRequest::Keep
                    },
                    t3_shortcut: if no_t3_shortcut {
                        install::ShortcutRequest::Disable
                    } else if cfg!(windows) && matches!(target, Target::T3code) {
                        install::ShortcutRequest::DefaultOn
                    } else {
                        install::ShortcutRequest::Keep
                    },
                    allow_overlap,
                },
            )
        }
        Command::Uninstall {
            target,
            force,
            dry_run,
            verbose,
            purge,
            yes,
        } => {
            return install::uninstall(
                &home()?,
                target,
                install::UninstallOptions {
                    force,
                    dry: dry_run,
                    verbose,
                    purge,
                    yes,
                },
            )
        }
        Command::Recover { abandon: true, yes } => install::abandon(&home()?, yes)?,
        Command::Recover { .. } => install::recover(&home()?)?,
        Command::Doctor => return install::doctor(&home()?),
        Command::Backups { action } => {
            let keep = match action {
                BackupCommand::List => None,
                BackupCommand::Prune { keep } => Some(keep),
            };
            install::backups::run(&home()?, keep)?;
        }
        Command::Scan {
            paths,
            denylist,
            tracked,
        } => {
            return Ok(u8::from(!inspect::scan(
                &repo,
                &paths,
                denylist.as_deref(),
                tracked,
            )?))
        }
        Command::Preset { action } => match action {
            PresetCommand::List => {
                for name in preset::list(&repo)? {
                    println!("{name}");
                }
            }
            PresetCommand::Show { name } => print!("{}", preset::source(&repo, &name)?),
            PresetCommand::Use { name, .. } => {
                let home = home()?;
                return install::select_preset(
                    &home,
                    preset::resolve_selection(&repo, &home, &name)?,
                );
            }
        },
        Command::T3 { action } => match action {
            T3Command::LocateAntigravity => t3::locate_antigravity(&home()?)?,
            T3Command::Launch {
                claude_config_dir,
                exe,
            } => t3::launch(&home()?, exe, claude_config_dir)?,
        },
        Command::Freeze {
            files,
            out,
            check,
            absolute,
        } => match check {
            Some(path) => {
                return Ok(u8::from(!inspect::check(
                    &repo,
                    &repo.join(path),
                    absolute,
                )?))
            }
            None => inspect::freeze(
                &repo,
                &files,
                &repo.join(out.context("missing --out")?),
                absolute,
            )?,
        },
    }
    Ok(0)
}

fn main() -> std::process::ExitCode {
    match run(Cli::parse()) {
        Ok(code) => code.into(),
        Err(err) => {
            eprintln!("wf: {err:#}");
            2.into()
        }
    }
}
