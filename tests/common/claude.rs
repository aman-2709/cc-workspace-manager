//! Fake Claude Code processes for process-level tests: `bash` started with `argv[0]` = `claude`
//! (never the real `claude`). Shared by `tests/hooks.rs` and `tests/registry.rs`.

use super::daemon::{wait_until, BIN};
use cc_workspace_manager::claude::hook::guarded_command;
use cc_workspace_manager::synth::SynthEnv;
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Stdio};

/// A fake `claude` (`bash` with `argv[0]` `claude`, `CLAUDE_PID=$$`) that runs one hook per line
/// written to its control FIFO (`<event> <input file>`), through the printed guarded command, and
/// stays alive until `exit` or it is killed. One process for a whole session, as Claude Code.
pub struct StepClaude {
    pub dir: PathBuf,
    child: Child,
    done: usize,
}

impl StepClaude {
    pub fn start(env: &SynthEnv, name: &str, options: &[&str]) -> Self {
        let dir = env.root.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("step-claude.sh");
        super::write_executable(
            &script,
            r#"#!/bin/bash
set -u
here=$(dirname "$0")
export CLAUDE_PID=$$
n=0
while read -r event input < "$here/ctl"; do
  [ "$event" = exit ] && break
  cmd=$(cat "$here/cmd-$event")
  sh -c "$cmd" < "$input" > "$here/out-$n"
  echo "$? $(wc -c < "$here/out-$n")" >> "$here/results"
  n=$((n + 1))
done
"#,
        );
        let ctl = dir.join("ctl");
        nix::unistd::mkfifo(&ctl, nix::sys::stat::Mode::from_bits_truncate(0o600)).unwrap();
        for event in cc_workspace_manager::claude::hook::EVENT_NAMES {
            std::fs::write(
                dir.join(format!("cmd-{event}")),
                guarded_command(BIN, event),
            )
            .unwrap();
        }
        let mut c = std::process::Command::new("/bin/bash");
        c.arg0("claude")
            .arg(&script)
            .args(options)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .envs(env.env_pairs())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0);
        let child = c.spawn().unwrap();
        Self {
            dir,
            child,
            done: 0,
        }
    }

    /// Run one hook with `input` and wait until it exited (0, nothing on stdout).
    pub fn step(&mut self, event: &str, input: &str) {
        let file = self.dir.join(format!("in-{}", self.done));
        std::fs::write(&file, input).unwrap();
        std::fs::write(
            self.dir.join("ctl"),
            format!("{event} {}\n", file.display()),
        )
        .unwrap();
        self.done += 1;
        let results = self.dir.join("results");
        let n = self.done;
        wait_until("the hook", 10, || {
            std::fs::read_to_string(&results).is_ok_and(|r| r.lines().count() == n)
        });
        let last = std::fs::read_to_string(&results)
            .unwrap()
            .lines()
            .last()
            .unwrap()
            .to_string();
        assert_eq!(last, "0 0", "{event}: status and stdout size");
    }

    pub fn pid(&self) -> u32 {
        self.child.id()
    }
}

impl Drop for StepClaude {
    fn drop(&mut self) {
        kill_group(&mut self.child);
    }
}

/// Kill the process group `child` leads, and reap it.
pub fn kill_group(child: &mut Child) {
    let pid = i32::try_from(child.id()).unwrap();
    let _ = nix::sys::signal::killpg(
        nix::unistd::Pid::from_raw(pid),
        nix::sys::signal::Signal::SIGKILL,
    );
    let _ = child.wait();
}

/// Field 22 of `/proc/<pid>/stat` (the start time in clock ticks since boot), parsed here
/// independently of the daemon's parser: what Claude Code writes as `procStart`.
pub fn proc_start(pid: u32) -> u64 {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap();
    // `comm` (field 2) may hold spaces and parentheses: count from the last `)`.
    let after = &stat[stat.rfind(')').unwrap() + 2..];
    after.split(' ').nth(22 - 3).unwrap().parse().unwrap()
}
