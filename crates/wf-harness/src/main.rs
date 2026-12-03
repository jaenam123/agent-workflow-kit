use clap::{Parser, Subcommand, ValueEnum};
use std::{
    env,
    io::{self, Read},
    path::PathBuf,
};
use wf_harness::{hooks, workers, Layout};

#[derive(Parser)]
#[command(about = "Session handoffs and bridge job observation")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}
#[derive(Subcommand)]
enum Command {
    Hook {
        event: Event,
        #[arg(long, value_enum, default_value = "claude")]
        host: hooks::Host,
    },
    #[command(hide = true)]
    IdleWatch {
        session: String,
    },
    WaitJobs {
        #[arg(required = true)]
        job_ids: Vec<String>,
        #[arg(long)]
        all: bool,
        #[arg(long, default_value = "65")]
        timeout_min: Option<u64>,
        #[arg(long, default_value_t = 5)]
        print_every_min: u64,
        #[arg(long, default_value_t = 0)]
        wake_every_min: u64,
    },
    Jobs,
    Config,
    #[cfg(windows)]
    Scheduler {
        action: Action,
        #[arg(long)]
        force: bool,
        #[arg(long, requires = "force")]
        yes: bool,
    },
    #[cfg(windows)]
    Watchdog {
        #[command(subcommand)]
        command: Watchdog,
    },
    #[cfg(windows)]
    ProcStart {
        pid: u32,
    },
}
#[derive(Clone, Copy, ValueEnum)]
enum Event {
    SessionStart,
    Prompt,
    Stop,
}
#[cfg(windows)]
#[derive(Clone, Copy, ValueEnum)]
enum Action {
    Status,
    Drain,
    Restart,
}
#[cfg(windows)]
#[derive(Subcommand)]
enum Watchdog {
    Once {
        #[arg(long)]
        dry_run: bool,
    },
    Status,
}

fn claude_on_path() -> Option<PathBuf> {
    let path = env::var_os("PATH")?;
    env::split_paths(&path)
        .filter(|dir| dir.is_absolute())
        .flat_map(|dir| ["claude.exe", "claude.cmd", "claude"].map(|name| dir.join(name)))
        .find(|path| path.is_file())
}

fn run(command: Command) -> io::Result<bool> {
    if matches!(command, Command::Hook { .. }) && hooks::disabled() {
        println!("{{}}");
        return Ok(true);
    }
    let layout = Layout::discover()?;
    match command {
        Command::Hook { event, host } => {
            if let Err(error) = hooks::prune_handoffs(&layout) {
                let warning = format!("warning: could not prune handoffs: {error}");
                if hooks::log(&layout, &warning).is_err() {
                    eprintln!("wf-harness: {warning}");
                }
            }
            let name = match event {
                Event::SessionStart => "session-start",
                Event::Prompt => "prompt",
                Event::Stop => "stop",
            };
            let mut input = String::new();
            io::stdin().read_to_string(&mut input)?;
            let input = serde_json::from_str(input.trim_start_matches('\u{feff}'))?;
            println!(
                "{}",
                hooks::run_for_host(&layout, &layout.config()?, name, input, host)?
            );
        }
        Command::IdleWatch { session } => {
            let decision = hooks::idle_watch(&layout, &session)?;
            hooks::log(&layout, decision)?;
        }
        Command::WaitJobs {
            job_ids,
            all,
            timeout_min,
            print_every_min,
            wake_every_min,
        } => {
            let options = workers::WaitOptions {
                all,
                timeout_min,
                print_every_min,
                wake_every_min,
            };
            println!(
                "{}",
                workers::wait_jobs(&layout.bridge, &job_ids, &options)?
            );
        }
        Command::Jobs => {
            for job in workers::recent_jobs(&layout.bridge) {
                println!("{} [{}]", job.line(), job.id);
            }
        }
        Command::Config => println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "config":layout.home.join("config.toml"), "harness":layout.config()?, "claude":claude_on_path()
            }))?
        ),
        #[cfg(windows)]
        Command::Scheduler { action, force, yes } => {
            let name = match action {
                Action::Status if force => {
                    return Err(io::Error::other("status does not support --force"))
                }
                Action::Status => "status",
                Action::Drain => "drain",
                Action::Restart => "restart",
            };
            return wf_harness::scheduler::control(&layout.bridge, name, force, yes);
        }
        #[cfg(windows)]
        Command::Watchdog { command } => match command {
            Watchdog::Once { dry_run } => {
                let rows = wf_harness::watchdog::once(&layout, &layout.config()?, dry_run)?;
                println!("{}", serde_json::to_string_pretty(&rows)?);
                return Ok(rows.iter().all(|r| r["verdict"] != "unobserved"));
            }
            Watchdog::Status => println!(
                "{}",
                wf_harness::watchdog::status(&layout, &layout.config()?)?
            ),
        },
        #[cfg(windows)]
        Command::ProcStart { pid } => {
            if let Some(time) = wf_harness::process_start(pid)? {
                println!("{time}");
            }
        }
    }
    Ok(true)
}

fn main() -> std::process::ExitCode {
    invoke(env::args_os())
}

fn invoke(args: impl Iterator<Item = std::ffi::OsString>) -> std::process::ExitCode {
    let args: Vec<_> = args.collect();
    let hook_mode = args.get(1).is_some_and(|arg| arg == "hook");
    let command = match Cli::try_parse_from(args) {
        Ok(cli) => cli.command,
        Err(error) => {
            let _ = error.print();
            if hook_mode && error.use_stderr() {
                println!("{{}}");
                return std::process::ExitCode::SUCCESS;
            }
            return (error.exit_code() as u8).into();
        }
    };
    let hook = matches!(command, Command::Hook { .. });
    let watcher = matches!(command, Command::IdleWatch { .. });
    match run(command) {
        Ok(true) => std::process::ExitCode::SUCCESS,
        Ok(false) => std::process::ExitCode::FAILURE,
        Err(e) => {
            eprintln!("wf-harness: {e}");
            if hook || watcher {
                if let Err(err) =
                    Layout::discover().and_then(|l| hooks::log(&l, &format!("error: {e}")))
                {
                    eprintln!("wf-harness: log unavailable: {err}");
                }
            }
            if hook {
                println!("{{}}");
                return std::process::ExitCode::SUCCESS;
            }
            std::process::ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hook_argument_errors_fail_open_and_other_usage_errors_exit_two() {
        for (args, expected) in [
            (vec![], 2),
            (vec!["unknown"], 2),
            (vec!["hook"], 0),
            (vec!["hook", "stop", "--host", "unknown"], 0),
            (vec!["hook", "unknown"], 0),
            (vec!["hook", "--help"], 0),
        ] {
            let code = invoke(std::iter::once("wf-harness").chain(args).map(Into::into));
            assert_eq!(code, std::process::ExitCode::from(expected));
        }
    }
}
