use crate::config::Config;
use crate::util::sq;
use anyhow::{Context, Result, bail};
use std::io::Write;
use std::process::{Command, Stdio};

pub const SSH_OPTS: [&str; 10] = [
    "-o",
    "BatchMode=yes",
    "-o",
    "ConnectTimeout=5",
    "-o",
    "ControlMaster=auto",
    "-o",
    "ControlPath=~/.ssh/cm-hsync-%C",
    "-o",
    "ControlPersist=120",
];

#[derive(Clone, Debug)]
pub struct Peer {
    pub alias: String,
    pub label: String,
    pub host: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Side {
    Local,
    Remote,
}

pub struct Output {
    pub stdout: Vec<u8>,
    pub stderr: String,
    pub ok: bool,
}

impl Peer {
    pub fn connect(cfg: &Config, me: &str) -> Result<Peer> {
        let mut errors = vec![];
        for l in cfg.links(me)? {
            let out = Command::new("ssh")
                .args(SSH_OPTS)
                .arg(&l.alias)
                .arg("cat /proc/sys/kernel/hostname")
                .stdin(Stdio::null())
                .output()
                .context("running ssh")?;
            if out.status.success() {
                let host = String::from_utf8_lossy(&out.stdout).trim().to_string();
                if host == me {
                    bail!("{} points back to this machine", l.alias);
                }
                return Ok(Peer { alias: l.alias.clone(), label: l.label.clone(), host });
            }
            errors.push(format!("{} ({}): {}", l.alias, l.label, String::from_utf8_lossy(&out.stderr).trim()));
        }
        bail!("other machine not reachable:\n  {}", errors.join("\n  "))
    }
}

pub fn rsync_rsh() -> String {
    format!("ssh {}", SSH_OPTS.join(" "))
}

fn command(side: Side, peer: &Peer, script: &str, args: &[String], ssh_flags: &[&str]) -> Command {
    let script = format!("cd \"$HOME\" || exit 97\n{script}");
    match side {
        Side::Local => {
            let mut c = Command::new("bash");
            c.arg("-c").arg(&script).arg("hsync").args(args);
            c
        }
        Side::Remote => {
            let mut remote = format!("bash -c {} hsync", sq(&script));
            for a in args {
                remote.push(' ');
                remote.push_str(&sq(a));
            }
            let mut c = Command::new("ssh");
            c.args(SSH_OPTS).args(ssh_flags).arg(&peer.alias).arg(remote);
            c
        }
    }
}

/// Run a bash script in $HOME on either side with the user's terminal, for programs that
/// ask something. True if it succeeded.
pub fn on_terminal(side: Side, peer: &Peer, script: &str, args: &[String]) -> Result<bool> {
    Ok(command(side, peer, script, args, &["-qt"]).status().context("spawning bash/ssh")?.success())
}

/// Run a bash script in $HOME on either side. Args become $1, $2, ...
pub fn run(side: Side, peer: &Peer, script: &str, args: &[String], stdin: Option<&[u8]>) -> Result<Output> {
    let mut child = command(side, peer, script, args, &[])
        .stdin(if stdin.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("spawning bash/ssh")?;
    let writer = stdin.map(|data| {
        let mut pipe = child.stdin.take().unwrap();
        let data = data.to_vec();
        std::thread::spawn(move || pipe.write_all(&data))
    });
    let out = child.wait_with_output()?;
    if let Some(w) = writer {
        let _ = w.join();
    }
    if side == Side::Remote && out.status.code() == Some(255) {
        bail!("connection to {} lost: {}", peer.alias, String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(Output { stdout: out.stdout, stderr: String::from_utf8_lossy(&out.stderr).into_owned(), ok: out.status.success() })
}
