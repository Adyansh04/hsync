use crate::state;
use crate::util::home;
use anyhow::{Context, Result, bail};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::process::Command;

/// Let the user edit `text` in $VISUAL, $EDITOR, nano or vi. `path` only lends its
/// extension, for syntax highlighting.
pub fn edit(path: &str, text: &str) -> Result<String> {
    let dir = home().join(state::DIR);
    fs::create_dir_all(&dir)?;
    let ext = Path::new(path).extension().and_then(|e| e.to_str()).unwrap_or("txt");
    let file = dir.join(format!("edit-{}.{ext}", std::process::id()));
    let result = run(&file, text);
    let _ = fs::remove_file(&file);
    result
}

fn run(file: &Path, text: &str) -> Result<String> {
    OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(file)?.write_all(text.as_bytes())?;
    let editor = ["VISUAL", "EDITOR"].iter().filter_map(|v| std::env::var(v).ok()).find(|v| !v.trim().is_empty());
    let script = match editor {
        Some(e) => format!(r#"{e} "$1""#),
        None => r#"if command -v nano >/dev/null; then nano --softwrap "$1"; else vi "$1"; fi"#.into(),
    };
    let status = Command::new("sh").args(["-c", &script, "sh"]).arg(file).status().context("starting the editor")?;
    if !status.success() {
        bail!("the editor ended with an error ({status})");
    }
    fs::read_to_string(file).context("reading the edited text")
}
