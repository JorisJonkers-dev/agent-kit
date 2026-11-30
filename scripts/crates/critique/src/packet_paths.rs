//! Whether a path or glob a critic's tool was given reaches outside the packet it works in: the check every client
//! that has read and search tools of its own makes of its stream afterwards, as a second layer behind its sandbox.

/// The segments of `path` once `.` and `..` are resolved lexically; none when a `..` climbs above where it starts.
fn resolved_segments(path: &str) -> Option<Vec<&str>> {
    let mut segments: Vec<&str> = Vec::new();
    for segment in path.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                segments.pop()?;
            }
            _ => segments.push(segment),
        }
    }
    Some(segments)
}

/// Whether a path a tool was given reaches outside the packet: the client resolves a relative path against its working
/// directory, takes an absolute one as it is, expands `~`, and drops a leading `@`.
pub fn outside_packet(raw: &str, packet_dir: &str) -> bool {
    let path = raw.strip_prefix('@').unwrap_or(raw);
    if path.starts_with('~') {
        return true;
    }
    if !path.starts_with('/') {
        return resolved_segments(path).is_none();
    }
    let root: Vec<&str> = packet_dir.split('/').filter(|segment| !segment.is_empty()).collect();
    let segments = resolved_segments(path).unwrap_or_default();
    segments.len() < root.len() || root.iter().zip(&segments).any(|(own, other)| own != other)
}

/// Whether a glob a tool was given can match outside the packet: an absolute or home glob, or one that climbs with `..`.
pub fn glob_outside(glob: &str) -> bool {
    glob.starts_with('/') || glob.starts_with('~') || glob.split('/').any(|segment| segment == "..")
}
