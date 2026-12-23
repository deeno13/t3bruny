//! The `bruny` command-line tool, run natively or inside WSL.

use crate::process;
use std::ffi::{OsStr, OsString};
use std::path::PathBuf;
use tokio::process::Command;

/// These resume a paused machine first unless told not to.
const WAKING: [&str; 4] = ["ssh", "exec", "push", "pull"];

#[derive(Clone, Debug, PartialEq)]
pub enum BrunyCli {
    /// Absolute path of the tool: GUI apps don't inherit the shell's `PATH`.
    Native(PathBuf),
    /// The tool inside a WSL distribution, reached from Windows.
    Wsl {
        wsl: PathBuf,
        distro: String,
        program: String,
    },
}

impl BrunyCli {
    /// The program and arguments of a background `bruny` call. The only place these are put
    /// together, so none can wake a Paused machine: `--no-wake` is always there for the
    /// subcommands that would.
    pub fn background_argv<A: AsRef<OsStr>>(
        &self,
        subcommand: &str,
        args: impl IntoIterator<Item = A>,
    ) -> Vec<OsString> {
        let mut argv = self.program();
        argv.push(subcommand.into());
        if WAKING.contains(&subcommand) {
            argv.push("--no-wake".into());
        }
        argv.extend(args.into_iter().map(|a| a.as_ref().to_owned()));
        argv
    }

    /// `background_argv` as a command ready to run.
    pub fn background_command<A: AsRef<OsStr>>(
        &self,
        subcommand: &str,
        args: impl IntoIterator<Item = A>,
    ) -> Command {
        let argv = self.background_argv(subcommand, args);
        let mut cmd = process::command(&argv[0]);
        cmd.args(&argv[1..]);
        cmd
    }

    fn program(&self) -> Vec<OsString> {
        match self {
            Self::Native(path) => vec![path.into()],
            // `--exec` skips the distribution's shell, which would expand the arguments again.
            Self::Wsl {
                wsl,
                distro,
                program,
            } => {
                vec![
                    wsl.into(),
                    "-d".into(),
                    distro.into(),
                    "--exec".into(),
                    program.into(),
                ]
            }
        }
    }
}
