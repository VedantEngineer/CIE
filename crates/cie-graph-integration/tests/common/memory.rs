//! Also used by the tests of the embedding model.

/// Memory of this process in MB: now, and the highest so far.
pub fn memory() -> Option<(u64, u64)> {
    if cfg!(windows) {
        let command = format!(
            "$p = Get-Process -Id {}; \"$($p.WorkingSet64) $($p.PeakWorkingSet64)\"",
            std::process::id()
        );
        let output = std::process::Command::new("powershell")
            .args(["-NoProfile", "-Command", &command])
            .output()
            .ok()?;
        let text = String::from_utf8(output.stdout).ok()?;
        let mut sizes = text.split_whitespace().map(str::parse::<u64>);
        let mut next = || Some(sizes.next()?.ok()? / 1_000_000);
        return Some((next()?, next()?));
    }
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    let size = |name: &str| {
        let line = status.lines().find_map(|line| line.strip_prefix(name))?;
        let kilobytes: u64 = line.split_whitespace().next()?.parse().ok()?;
        Some(kilobytes * 1_024 / 1_000_000)
    };
    Some((size("VmRSS:")?, size("VmHWM:")?))
}
