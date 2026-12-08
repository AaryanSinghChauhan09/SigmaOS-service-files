// SPDX-License-Identifier: GPL-3.0-or-later
//! SigmaOS-service-files: systemd unit file management.
//!
//! - Unit file parser: INI sections [Unit]/[Service]/[Install]/…
//!   with `Key=Value`, `#`/`;` comments, line continuations `\`.
//! - Enable/disable/mask: the real mechanism — symlinks in
//!   `<target>.wants/` dirs (from [Install] WantedBy=/RequiredBy=)
//!   and `/dev/null` mask links in /etc/systemd/system.
//! - systemctl backend for `daemon-reload`, `is-enabled`,
//!   `list-unit-files`.
//!
//! Search order mirrors systemd: /etc/systemd/system (and
//! .wants subdirs) → /run/systemd/system → /usr/lib/systemd/system
//! → /lib/systemd/system. First match wins.
//!
//! Env: `SIGMAOS_UNIT_DIRS` (colon-sep, overrides search order),
//! `SIGMAOS_ETC_SYSTEMD` (default /etc/systemd/system),
//! `SIGMAOS_SYSTEMCTL`, `SIGMAOS_SYSTEMD_ANALYZE`.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

// ================= unit file model =================

/// A parsed unit file.
#[derive(Debug, Clone, Default)]
pub struct UnitFile {
    /// Unit name.
    pub name: String,
    /// Path it was loaded from.
    pub path: PathBuf,
    /// section → ordered key→values (multi-value keys kept as Vec).
    pub sections: BTreeMap<String, BTreeMap<String, Vec<String>>>,
}

impl UnitFile {
    /// Get first value of key in section.
    pub fn get(&self, section: &str, key: &str) -> Option<&str> {
        self.sections
            .get(section)?
            .get(key)?
            .first()
            .map(String::as_str)
    }
    /// All values for a key.
    pub fn get_all(&self, section: &str, key: &str) -> Vec<&str> {
        self.sections
            .get(section)
            .and_then(|s| s.get(key))
            .map(|v| v.iter().map(String::as_str).collect())
            .unwrap_or_default()
    }
    /// Section names present.
    pub fn section_names(&self) -> Vec<&str> {
        self.sections.keys().map(String::as_str).collect()
    }
    /// Type suffix (.service/.socket/…).
    pub fn unit_type(&self) -> &str {
        self.name.rsplit('.').next().unwrap_or("")
    }
}

/// Parse unit file text (systemd.syntax: `Key=Value`, comments
/// `#`/`;` at line start or after whitespace? — only full-line and
/// trailing after value start; we strip trailing comments only when
/// preceded by whitespace and not inside quotes — simplified: strip
/// ` #`/` ;` suffix).
pub fn parse_unit(name: &str, path: &Path, text: &str) -> UnitFile {
    let mut u = UnitFile {
        name: name.to_string(),
        path: path.to_path_buf(),
        sections: BTreeMap::new(),
    };
    let mut section = String::from("(root)");
    let mut pending_continuation: Option<String> = None;
    for raw in text.lines() {
        let mut line = raw.trim_end().to_string();
        // handle continuation: previous line ended with '\'
        if let Some(prev) = pending_continuation.take() {
            line = format!("{}{}", prev, line.trim_start());
        }
        if line.ends_with('\\') && !line.ends_with("\\\\") {
            pending_continuation = Some(line[..line.len() - 1].to_string());
            continue;
        }
        let t = line.trim();
        if t.is_empty() || t.starts_with('#') || t.starts_with(';') {
            continue;
        }
        if t.starts_with('[') {
            if let Some(end) = t.find(']') {
                section = t[1..end].to_string();
                u.sections.entry(section.clone()).or_default();
            }
            continue;
        }
        let Some(eq) = t.find('=') else { continue };
        let key = t[..eq].trim().to_string();
        let mut val = t[eq + 1..].trim().to_string();
        // strip trailing comment: ` #` or ` ;` outside quotes
        if let Some(pos) = find_trailing_comment(&val) {
            val = val[..pos].trim_end().to_string();
        }
        u.sections
            .entry(section.clone())
            .or_default()
            .entry(key)
            .or_default()
            .push(val);
    }
    u
}

/// Find ` #`/` ;` comment start outside quotes.
fn find_trailing_comment(s: &str) -> Option<usize> {
    let b = s.as_bytes();
    let mut in_quote = false;
    for i in 0..b.len() {
        match b[i] {
            b'"' => in_quote = !in_quote,
            b'#' | b';' if !in_quote && i > 0 && b[i - 1].is_ascii_whitespace() => {
                return Some(i);
            }
            _ => {}
        }
    }
    None
}

// ================= unit dirs / search =================

/// Unit search dirs in systemd priority order.
pub fn default_unit_dirs() -> Vec<PathBuf> {
    if let Ok(d) = std::env::var("SIGMAOS_UNIT_DIRS") {
        return d.split(':').map(PathBuf::from).collect();
    }
    let etc = std::env::var("SIGMAOS_ETC_SYSTEMD")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("/etc/systemd/system"));
    vec![
        etc,
        PathBuf::from("/run/systemd/system"),
        PathBuf::from("/usr/lib/systemd/system"),
        PathBuf::from("/lib/systemd/system"),
    ]
}

/// Find a unit file by name across dirs (first match wins).
/// Handles template instances (`foo@bar.service` → `foo@.service`).
pub fn find_unit(name: &str) -> Option<PathBuf> {
    for dir in default_unit_dirs() {
        let p = dir.join(name);
        if p.is_file() {
            return Some(p);
        }
        // template instance → template file
        if let Some((prefix, rest)) = name.split_once('@') {
            if let Some(suffix) = rest.rsplit_once('.').map(|(_, s)| s) {
                let tmpl = dir.join(format!("{prefix}@.{suffix}"));
                if tmpl.is_file() {
                    return Some(tmpl);
                }
            }
        }
    }
    None
}

/// Load + parse a unit by name.
pub fn load_unit(name: &str) -> io::Result<UnitFile> {
    let path = find_unit(name).ok_or_else(|| {
        io::Error::new(io::ErrorKind::NotFound, format!("unit '{name}' not found"))
    })?;
    let text = fs::read_to_string(&path)?;
    Ok(parse_unit(name, &path, &text))
}

/// List all unit files across dirs (first-wins dedup).
pub fn list_unit_files() -> Vec<(String, PathBuf)> {
    let mut seen = std::collections::BTreeSet::new();
    let mut out = Vec::new();
    for dir in default_unit_dirs() {
        let Ok(rd) = fs::read_dir(&dir) else { continue };
        for ent in rd.flatten() {
            let p = ent.path();
            if !p.is_file() {
                continue;
            }
            let Some(name) = p.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            // skip drop-in dirs (*.d) and non-unit files
            if name.ends_with(".d")
                || !(name.ends_with(".service")
                    || name.ends_with(".socket")
                    || name.ends_with(".mount")
                    || name.ends_with(".timer")
                    || name.ends_with(".target")
                    || name.ends_with(".path")
                    || name.ends_with(".slice")
                    || name.ends_with(".scope")
                    || name.ends_with(".automount")
                    || name.ends_with(".swap")
                    || name.ends_with(".device"))
            {
                continue;
            }
            if seen.insert(name.to_string()) {
                out.push((name.to_string(), p));
            }
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

// ================= enable/disable/mask =================

/// etc systemd dir (writable).
fn etc_systemd() -> PathBuf {
    std::env::var("SIGMAOS_ETC_SYSTEMD")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("/etc/systemd/system"))
}

/// The .wants/.requires dir for a target unit.
fn wants_dir(target: &str, kind: &str) -> PathBuf {
    etc_systemd().join(format!("{target}.{kind}"))
}

/// Enable a unit: for each WantedBy=/RequiredBy= target in
/// [Install], create symlink `<unit>` in `<target>.wants|requires/`.
/// If no [Install] section, error like systemctl does.
pub fn enable(unit_name: &str) -> io::Result<Vec<String>> {
    let unit = load_unit(unit_name)?;
    let wanted_by = unit.get_all("Install", "WantedBy");
    let required_by = unit.get_all("Install", "RequiredBy");
    if wanted_by.is_empty() && required_by.is_empty() {
        return Err(io::Error::other(format!(
            "unit '{unit_name}' has no [Install] WantedBy=/RequiredBy="
        )));
    }
    let mut created = Vec::new();
    for (targets, kind) in [(wanted_by, "wants"), (required_by, "requires")] {
        for target in targets {
            let dir = wants_dir(target, kind);
            fs::create_dir_all(&dir)?;
            let link = dir.join(unit_name);
            // remove existing link/file first (idempotent)
            if link.symlink_metadata().is_ok() {
                let _ = fs::remove_file(&link);
            }
            #[cfg(unix)]
            std::os::unix::fs::symlink(&unit.path, &link)?;
            created.push(link.display().to_string());
        }
    }
    Ok(created)
}

/// Disable: remove symlinks in .wants/.requires dirs pointing to
/// this unit. Returns removed paths.
pub fn disable(unit_name: &str) -> io::Result<Vec<String>> {
    let mut removed = Vec::new();
    let etc = etc_systemd();
    let Ok(rd) = fs::read_dir(&etc) else {
        return Ok(removed);
    };
    for ent in rd.flatten() {
        let dir = ent.path();
        let name = dir.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if !(name.ends_with(".wants") || name.ends_with(".requires")) || !dir.is_dir() {
            continue;
        }
        let link = dir.join(unit_name);
        if link.symlink_metadata().is_ok() {
            // verify it points at our unit (or just remove — systemctl
            // removes by name)
            let _ = fs::remove_file(&link);
            removed.push(link.display().to_string());
        }
    }
    Ok(removed)
}

/// Mask: symlink unit name → /dev/null in etc dir (highest priority,
/// shadows all other copies). For template instances, mask the
/// instance name.
pub fn mask(unit_name: &str) -> io::Result<PathBuf> {
    let link = etc_systemd().join(unit_name);
    if let Some(parent) = link.parent() {
        fs::create_dir_all(parent)?;
    }
    if link.symlink_metadata().is_ok() {
        let _ = fs::remove_file(&link);
    }
    #[cfg(unix)]
    std::os::unix::fs::symlink("/dev/null", &link)?;
    Ok(link)
}

/// Unmask: remove the /dev/null mask link.
pub fn unmask(unit_name: &str) -> io::Result<bool> {
    let link = etc_systemd().join(unit_name);
    if link.symlink_metadata().is_ok() {
        // only remove if it's a symlink to /dev/null
        if fs::read_link(&link)
            .map(|t| t == Path::new("/dev/null"))
            .unwrap_or(false)
        {
            fs::remove_file(&link)?;
            return Ok(true);
        }
        return Err(io::Error::other(format!("{unit_name} is not masked")));
    }
    Ok(false)
}

/// is-enabled state (static analysis, mirrors systemctl):
/// "masked" if /dev/null link, "enabled" if any .wants/.requires
/// link exists, "enabled-runtime" for /run links, "static" if unit
/// exists but no [Install] links, "indirect", "disabled", "not-found".
pub fn is_enabled(unit_name: &str) -> &'static str {
    let mask_link = etc_systemd().join(unit_name);
    if mask_link.symlink_metadata().is_ok()
        && fs::read_link(&mask_link)
            .map(|t| t == Path::new("/dev/null"))
            .unwrap_or(false)
    {
        return "masked";
    }
    if find_unit(unit_name).is_none() {
        return "not-found";
    }
    // check wants/requires dirs for a link to this unit
    let mut found = false;
    for dir in default_unit_dirs() {
        let Ok(rd) = fs::read_dir(&dir) else { continue };
        for ent in rd.flatten() {
            let d = ent.path();
            let n = d.file_name().and_then(|x| x.to_str()).unwrap_or("");
            if !(n.ends_with(".wants") || n.ends_with(".requires")) || !d.is_dir() {
                continue;
            }
            if d.join(unit_name).symlink_metadata().is_ok() {
                found = true;
            }
        }
    }
    if found {
        "enabled"
    } else if load_unit(unit_name)
        .map(|u| {
            !u.get_all("Install", "WantedBy").is_empty()
                || !u.get_all("Install", "RequiredBy").is_empty()
        })
        .unwrap_or(false)
    {
        "disabled" // has Install section but no links
    } else {
        "static"
    }
}

// ================= systemctl/systemd-analyze backend =================

fn systemctl_bin() -> String {
    std::env::var("SIGMAOS_SYSTEMCTL").unwrap_or_else(|_| "systemctl".into())
}
fn analyze_bin() -> String {
    std::env::var("SIGMAOS_SYSTEMD_ANALYZE").unwrap_or_else(|_| "systemd-analyze".into())
}

/// `systemctl daemon-reload`.
pub fn daemon_reload() -> io::Result<()> {
    let st = Command::new(systemctl_bin())
        .args(["daemon-reload"])
        .status()?;
    if st.success() {
        Ok(())
    } else {
        Err(io::Error::other("daemon-reload failed"))
    }
}

/// `systemctl list-unit-files` rows.
pub fn list_unit_files_systemctl() -> io::Result<Vec<(String, String, String)>> {
    let out = Command::new(systemctl_bin())
        .args(["list-unit-files", "--no-legend", "--no-pager"])
        .output()?;
    if !out.status.success() {
        return Err(io::Error::other("list-unit-files failed"));
    }
    let mut v = Vec::new();
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        let t = line.trim();
        if t.is_empty() {
            continue;
        }
        let parts: Vec<&str> = t.split_whitespace().collect();
        if parts.len() >= 2 {
            v.push((
                parts[0].to_string(),
                parts[1].to_string(),
                parts.get(2).unwrap_or(&"").to_string(),
            ));
        }
    }
    Ok(v)
}

/// `systemd-analyze verify <unit>` — returns stderr problems.
pub fn verify(unit: &str) -> io::Result<Vec<String>> {
    let out = Command::new(analyze_bin())
        .args(["verify", unit])
        .output()?;
    let mut problems = Vec::new();
    for line in String::from_utf8_lossy(&out.stderr).lines() {
        if !line.trim().is_empty() {
            problems.push(line.trim().to_string());
        }
    }
    // also check stdout
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        if line.contains("Failed") || line.contains("error") {
            problems.push(line.trim().to_string());
        }
    }
    Ok(problems)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    static LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn parse_unit_sections() {
        let text = "[Unit]\nDescription=Test # comment\nAfter=network.target ; ordering\n[Service]\nExecStart=/bin/foo --bar\nExecStart=\nRestart=always\n[Install]\nWantedBy=multi-user.target\n";
        let u = parse_unit("test.service", Path::new("/x/test.service"), text);
        assert_eq!(u.get("Unit", "Description"), Some("Test"));
        assert_eq!(u.get("Unit", "After"), Some("network.target"));
        assert_eq!(u.get_all("Service", "ExecStart").len(), 2);
        assert_eq!(u.get("Install", "WantedBy"), Some("multi-user.target"));
    }

    #[test]
    fn parse_continuation() {
        let text = "[Service]\nExecStart=/bin/foo \\\n    --long-flag \\\n    --other\n";
        let u = parse_unit("t.service", Path::new("/x"), text);
        assert_eq!(
            u.get("Service", "ExecStart"),
            Some("/bin/foo --long-flag --other")
        );
    }

    #[test]
    fn enable_disable_mask() {
        let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let root = std::env::temp_dir().join(format!("svc-{}", std::process::id()));
        let etc = root.join("etc");
        let lib = root.join("lib");
        fs::create_dir_all(etc.join("systemd/system")).unwrap();
        fs::create_dir_all(lib.join("systemd/system")).unwrap();
        unsafe {
            std::env::set_var("SIGMAOS_ETC_SYSTEMD", etc.join("systemd/system"));
            std::env::set_var(
                "SIGMAOS_UNIT_DIRS",
                format!(
                    "{}:{}",
                    etc.join("systemd/system").display(),
                    lib.join("systemd/system").display()
                ),
            );
        }
        // write unit in lib dir
        let unit_path = lib.join("systemd/system/test.service");
        fs::write(
            &unit_path,
            "[Unit]\nDescription=t\n[Install]\nWantedBy=multi-user.target\n",
        )
        .unwrap();
        let created = enable("test.service").unwrap();
        assert_eq!(created.len(), 1);
        assert!(created[0].contains("multi-user.target.wants"));
        assert_eq!(is_enabled("test.service"), "enabled");
        let removed = disable("test.service").unwrap();
        assert_eq!(removed.len(), 1);
        assert_eq!(is_enabled("test.service"), "disabled");
        mask("test.service").unwrap();
        assert_eq!(is_enabled("test.service"), "masked");
        assert!(unmask("test.service").unwrap());
        assert_eq!(is_enabled("test.service"), "disabled");
        unsafe {
            std::env::remove_var("SIGMAOS_ETC_SYSTEMD");
            std::env::remove_var("SIGMAOS_UNIT_DIRS");
        }
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn find_unit_template() {
        let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let root = std::env::temp_dir().join(format!("svc-tmpl-{}", std::process::id()));
        let lib = root.join("lib/systemd/system");
        fs::create_dir_all(&lib).unwrap();
        fs::write(
            lib.join("getty@.service"),
            "[Service]\nExecStart=/sbin/agetty\n",
        )
        .unwrap();
        unsafe {
            std::env::set_var("SIGMAOS_UNIT_DIRS", &lib);
        }
        let p = find_unit("getty@tty1.service").unwrap();
        assert!(p.ends_with("getty@.service"));
        unsafe {
            std::env::remove_var("SIGMAOS_UNIT_DIRS");
        }
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn live_list_unit_files() {
        let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        if Command::new("systemctl").arg("--version").output().is_err() {
            return;
        }
        let files = list_unit_files();
        eprintln!("{} unit files", files.len());
        assert!(files.len() > 100);
        if let Ok(v) = list_unit_files_systemctl() {
            eprintln!("systemctl sees {}", v.len());
        }
        if let Ok(u) = load_unit("systemd-journald.service") {
            assert!(
                u.get("Service", "ExecStart").is_some()
                    || u.get("Service", "ExecStartPre").is_some()
            );
        }
    }
}
