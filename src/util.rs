use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Quote a string for a POSIX shell: wrap in single quotes, escape embedded ones.
pub fn sq(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

pub fn home() -> PathBuf {
    PathBuf::from(std::env::var("HOME").expect("HOME is not set"))
}

pub fn local_hostname() -> String {
    std::fs::read_to_string("/proc/sys/kernel/hostname").map(|s| s.trim().to_string()).unwrap_or_else(|_| "this-pc".into())
}

pub fn now_secs() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

/// Local time via date(1), e.g. `stamp("%Y%m%d-%H%M%S")`.
pub fn stamp(fmt: &str) -> String {
    std::process::Command::new("date")
        .arg(format!("+{fmt}"))
        .output()
        .ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| now_secs().to_string())
}

pub fn human_size(n: u64) -> String {
    const U: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = n as f64;
    let mut i = 0;
    while v >= 1024.0 && i < U.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 { format!("{n} B") } else { format!("{v:.1} {}", U[i]) }
}

/// "3 min ago", "2 days ago"... from a unix mtime.
pub fn ago(mtime: i64) -> String {
    let d = now_secs() - mtime;
    if d < 0 {
        return "in the future".into();
    }
    let (n, unit) = match d {
        0..=59 => (d, "s"),
        60..=3599 => (d / 60, "min"),
        3600..=86_399 => (d / 3600, "h"),
        _ => (d / 86_400, "d"),
    };
    format!("{n} {unit} ago")
}

pub fn is_text(bytes: &[u8]) -> bool {
    !bytes[..bytes.len().min(8192)].contains(&0) && std::str::from_utf8(bytes).is_ok()
}

/// Split NUL-terminated fields. Non-UTF-8 fields become None so callers can skip
/// the record rather than mangle a path.
pub fn split_nul(bytes: &[u8]) -> Vec<Option<String>> {
    if bytes.is_empty() {
        return vec![];
    }
    let mut v: Vec<Option<String>> = bytes.split(|b| *b == 0).map(|s| String::from_utf8(s.to_vec()).ok()).collect();
    if bytes.last() == Some(&0) {
        v.pop();
    }
    v
}

/// Resolve a path the user typed, like git does: relative to the current folder,
/// or `~/...`, or absolute. Returns it relative to $HOME, which it must be inside.
pub fn normalize_item(input: &str) -> Result<String, String> {
    resolve(input, &current_dir(), &home())
}

/// The shell's logical working directory if it is the same folder as the physical one,
/// so paths reached through a symlink inside $HOME still resolve under $HOME.
fn current_dir() -> PathBuf {
    let physical = std::env::current_dir().unwrap_or_else(|_| home());
    let same = |p: &Path| match (std::fs::metadata(p), std::fs::metadata(&physical)) {
        (Ok(a), Ok(b)) => (a.dev(), a.ino()) == (b.dev(), b.ino()),
        _ => false,
    };
    std::env::var_os("PWD").map(PathBuf::from).filter(|p| p.is_absolute() && same(p)).unwrap_or(physical)
}

fn resolve(input: &str, cwd: &Path, home: &Path) -> Result<String, String> {
    let input = input.trim();
    if input.is_empty() {
        return Err("empty path".into());
    }
    let joined = match input.strip_prefix('~') {
        Some("") => home.to_path_buf(),
        Some(rest) if rest.starts_with('/') => home.join(&rest[1..]),
        _ => cwd.join(input),
    };
    let mut abs = PathBuf::from("/");
    for c in joined.components() {
        match c {
            Component::Normal(part) => abs.push(part),
            Component::ParentDir => {
                abs.pop();
            }
            _ => {}
        }
    }
    let rel = abs.strip_prefix(home).map_err(|_| format!("{input} is outside your home folder"))?;
    match rel.to_str() {
        Some("") => Err("refusing to track your whole home folder; pick folders inside it".into()),
        Some(r) => Ok(r.to_string()),
        None => Err(format!("{input} is not valid UTF-8")),
    }
}

/// True if `path` is `item` or lies inside it.
pub fn under(path: &str, item: &str) -> bool {
    path == item || (path.len() > item.len() && path.starts_with(item) && path.as_bytes()[item.len()] == b'/')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quoting_survives_the_shell() {
        for s in ["plain", "with space", "it's", "a'b'c", "$HOME `x` \"q\"", "-dash", "new\nline"] {
            let out = std::process::Command::new("sh").arg("-c").arg(format!("printf %s {}", sq(s))).output().unwrap();
            assert_eq!(String::from_utf8(out.stdout).unwrap(), s);
        }
    }

    #[test]
    fn nul_split() {
        assert_eq!(split_nul(b"a\0b c\0"), vec![Some("a".into()), Some("b c".into())]);
        assert_eq!(split_nul(b""), Vec::<Option<String>>::new());
        assert_eq!(split_nul(b"x\0\xff\0"), vec![Some("x".into()), None]);
    }

    #[test]
    fn resolve_paths_like_git() {
        let (cwd, home) = (Path::new("/home/me/proj/sub"), Path::new("/home/me"));
        let r = |s| resolve(s, cwd, home);
        assert_eq!(r(".").unwrap(), "proj/sub");
        assert_eq!(r("./a//b/").unwrap(), "proj/sub/a/b");
        assert_eq!(r("..").unwrap(), "proj");
        assert_eq!(r("../other dir").unwrap(), "proj/other dir");
        assert_eq!(r("~/Documents").unwrap(), "Documents");
        assert_eq!(r("/home/me/x/y").unwrap(), "x/y");
        assert!(r("~").is_err());
        assert!(r("../..").is_err());
        assert!(r("/home/meow").is_err());
        assert!(r("/etc").is_err());
        assert!(r("").is_err());
    }

    #[test]
    fn under_works() {
        assert!(under("a/b", "a"));
        assert!(under("a", "a"));
        assert!(!under("ab/c", "a"));
        assert!(!under("a", "a/b"));
    }

    #[test]
    fn sizes() {
        assert_eq!(human_size(0), "0 B");
        assert_eq!(human_size(1536), "1.5 KB");
        assert_eq!(human_size(5 * 1024 * 1024 * 1024), "5.0 GB");
    }
}
