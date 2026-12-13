//! Registers `susuharai watch` with the OS scheduler: Task Scheduler on
//! Windows, launchd on macOS and a systemd user timer elsewhere.
//!
//! The functions that build commands and files are pure, so they are tested
//! without touching the system; `install` and `uninstall` run them.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};
use susuharai_core::history::root_id;

/// How often the watch runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub(crate) enum Every {
    Hourly,
    Daily,
}

impl Every {
    const fn seconds(self) -> u64 {
        match self {
            Self::Hourly => 3600,
            Self::Daily => 86_400,
        }
    }
}

/// A scheduled run of this program with `args`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Job {
    /// Unique per watched root: `susuharai-watch-<id>`.
    pub(crate) name: String,
    pub(crate) program: PathBuf,
    pub(crate) args: Vec<String>,
}

impl Job {
    pub(crate) fn new(root: &Path, program: PathBuf, args: Vec<String>) -> Self {
        Self {
            name: format!("susuharai-watch-{}", &root_id(root)[..8]),
            program,
            args,
        }
    }

    fn words(&self) -> impl Iterator<Item = String> + '_ {
        std::iter::once(self.program.display().to_string()).chain(self.args.iter().cloned())
    }
}

/// `schtasks` arguments that create (or replace) the task.
pub(crate) fn schtasks_create(job: &Job, every: Every) -> Vec<String> {
    let schedule = match every {
        Every::Hourly => "HOURLY",
        Every::Daily => "DAILY",
    };
    let command = job
        .words()
        .map(|w| format!("\"{w}\""))
        .collect::<Vec<_>>()
        .join(" ");
    [
        "/Create", "/F", "/TN", &job.name, "/SC", schedule, "/TR", &command,
    ]
    .map(str::to_owned)
    .to_vec()
}

/// `schtasks` arguments that delete the task.
pub(crate) fn schtasks_delete(job: &Job) -> Vec<String> {
    ["/Delete", "/F", "/TN", &job.name]
        .map(str::to_owned)
        .to_vec()
}

/// A launchd agent that runs the job every `every`.
pub(crate) fn launchd_plist(job: &Job, every: Every) -> String {
    let mut args = String::new();
    for w in job.words() {
        let _ = writeln!(args, "    <string>{}</string>", xml_escape(&w));
    }
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key>
  <string>{label}</string>
  <key>ProgramArguments</key>
  <array>
{args}  </array>
  <key>StartInterval</key>
  <integer>{secs}</integer>
  <key>RunAtLoad</key>
  <true/>
</dict>
</plist>
"#,
        label = xml_escape(&job.name),
        secs = every.seconds(),
    )
}

/// The systemd service that runs the job once.
pub(crate) fn systemd_service(job: &Job) -> String {
    let command = job
        .words()
        .map(|w| systemd_quote(&w))
        .collect::<Vec<_>>()
        .join(" ");
    format!("[Unit]\nDescription=susuharai watch\n\n[Service]\nType=oneshot\nExecStart={command}\n")
}

/// The systemd timer that starts the service every `every`.
pub(crate) fn systemd_timer(every: Every) -> String {
    let calendar = match every {
        Every::Hourly => "hourly",
        Every::Daily => "daily",
    };
    format!(
        "[Unit]\nDescription=susuharai watch\n\n[Timer]\nOnCalendar={calendar}\nPersistent=true\n\n[Install]\nWantedBy=timers.target\n"
    )
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn systemd_quote(s: &str) -> String {
    let escaped = s
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('%', "%%");
    format!("\"{escaped}\"")
}

/// Registers the job with the OS scheduler and returns what was done.
///
/// # Errors
///
/// Fails if no home folder is known (macOS, Linux), a file cannot be
/// written, or the scheduler command fails.
pub(crate) fn install(job: &Job, every: Every) -> Result<String> {
    if cfg!(windows) {
        run("schtasks", &schtasks_create(job, every))?;
        Ok(format!("Created the scheduled task {}.", job.name))
    } else if cfg!(target_os = "macos") {
        let plist = launchd_path(job)?;
        write_file(&plist, &launchd_plist(job, every))?;
        run("launchctl", &["load".into(), "-w".into(), path_arg(&plist)])?;
        Ok(format!("Loaded the launchd agent {}.", plist.display()))
    } else {
        let (service, timer) = systemd_paths(job)?;
        write_file(&service, &systemd_service(job))?;
        write_file(&timer, &systemd_timer(every))?;
        run("systemctl", &["--user".into(), "daemon-reload".into()])?;
        run(
            "systemctl",
            &[
                "--user".into(),
                "enable".into(),
                "--now".into(),
                format!("{}.timer", job.name),
            ],
        )?;
        Ok(format!("Enabled the systemd timer {}.", timer.display()))
    }
}

/// Removes the job from the OS scheduler and returns what was done.
///
/// # Errors
///
/// Fails if the scheduler command fails or a file cannot be removed.
pub(crate) fn uninstall(job: &Job) -> Result<String> {
    if cfg!(windows) {
        run("schtasks", &schtasks_delete(job))?;
        Ok(format!("Deleted the scheduled task {}.", job.name))
    } else if cfg!(target_os = "macos") {
        let plist = launchd_path(job)?;
        run(
            "launchctl",
            &["unload".into(), "-w".into(), path_arg(&plist)],
        )?;
        remove_file(&plist)?;
        Ok(format!("Removed the launchd agent {}.", plist.display()))
    } else {
        let (service, timer) = systemd_paths(job)?;
        run(
            "systemctl",
            &[
                "--user".into(),
                "disable".into(),
                "--now".into(),
                format!("{}.timer", job.name),
            ],
        )?;
        remove_file(&service)?;
        remove_file(&timer)?;
        run("systemctl", &["--user".into(), "daemon-reload".into()])?;
        Ok(format!("Removed the systemd timer {}.", timer.display()))
    }
}

fn home() -> Result<PathBuf> {
    std::env::home_dir().context("no home folder to install the schedule in")
}

fn launchd_path(job: &Job) -> Result<PathBuf> {
    Ok(home()?
        .join("Library/LaunchAgents")
        .join(format!("{}.plist", job.name)))
}

fn systemd_paths(job: &Job) -> Result<(PathBuf, PathBuf)> {
    let dir = home()?.join(".config/systemd/user");
    Ok((
        dir.join(format!("{}.service", job.name)),
        dir.join(format!("{}.timer", job.name)),
    ))
}

fn path_arg(path: &Path) -> String {
    path.display().to_string()
}

fn write_file(path: &Path, text: &str) -> Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("cannot create {}", dir.display()))?;
    }
    std::fs::write(path, text).with_context(|| format!("cannot write {}", path.display()))
}

fn remove_file(path: &Path) -> Result<()> {
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            Err(e).with_context(|| format!("cannot remove {}", path.display()))
        }
        _ => Ok(()),
    }
}

fn run(program: &str, args: &[String]) -> Result<()> {
    let output = Command::new(program)
        .args(args)
        .output()
        .with_context(|| format!("cannot run {program}"))?;
    if !output.status.success() {
        bail!(
            "{program} failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn job() -> Job {
        Job::new(
            Path::new("/home/me/dev"),
            PathBuf::from("/opt/my tools/susuharai"),
            vec!["watch".into(), "/home/me/dev".into()],
        )
    }

    #[test]
    fn job_name_is_stable_per_root() {
        let name = job().name;
        assert!(name.starts_with("susuharai-watch-"), "{name}");
        assert_eq!(name.len(), "susuharai-watch-".len() + 8);
        assert_eq!(job().name, name, "same root, same name");
    }

    #[test]
    fn schtasks_runs_the_quoted_command_on_a_schedule() {
        let job = job();
        let args = schtasks_create(&job, Every::Daily);
        assert_eq!(
            &args[..6],
            ["/Create", "/F", "/TN", &job.name, "/SC", "DAILY"]
        );
        assert_eq!(
            args[7],
            r#""/opt/my tools/susuharai" "watch" "/home/me/dev""#
        );
        assert_eq!(schtasks_delete(&job), ["/Delete", "/F", "/TN", &job.name]);
    }

    #[test]
    fn launchd_plist_lists_each_argument_and_the_interval() {
        let plist = launchd_plist(&job(), Every::Hourly);
        assert!(
            plist.contains("<string>/opt/my tools/susuharai</string>"),
            "{plist}"
        );
        assert!(plist.contains("<string>watch</string>"), "{plist}");
        assert!(plist.contains("<integer>3600</integer>"), "{plist}");
    }

    #[test]
    fn systemd_units_quote_arguments_and_set_the_calendar() {
        let mut job = job();
        job.args.push("100%".into());
        let service = systemd_service(&job);
        assert!(
            service
                .contains(r#"ExecStart="/opt/my tools/susuharai" "watch" "/home/me/dev" "100%%""#),
            "{service}"
        );
        assert!(systemd_timer(Every::Daily).contains("OnCalendar=daily"));
    }

    #[test]
    fn xml_special_characters_are_escaped() {
        assert_eq!(xml_escape("a&b<c>"), "a&amp;b&lt;c&gt;");
    }
}
