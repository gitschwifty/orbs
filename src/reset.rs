use crate::{orb::Orb, orb_store::OrbStore};
/// Materializes a reset and its diagnostics. Shared mode journals this entire
/// intent before calling here, so an interrupted projection can be replayed.
///
/// # Errors
/// Returns an error if an affected pipeline is locked or a record cannot be read or persisted.
pub fn persist_reset(
    base: &std::path::Path,
    orb: &Orb,
    event: &crate::audit::AuditEvent,
) -> std::io::Result<()> {
    let mut mirrors = Vec::new();
    let pipelines = base.join("pipelines");
    if pipelines.exists() {
        for entry in std::fs::read_dir(pipelines)? {
            let path = entry?.path();
            if !path.is_dir() {
                continue;
            }
            let store = OrbStore::new(path.join("orbs.jsonl"));
            if store.load_by_id(&orb.id)?.is_some() {
                if path.join(".lock").exists() {
                    return Err(std::io::Error::other(format!(
                        "pipeline {} has an incomplete mutation; recover it before reset",
                        path.display()
                    )));
                }
                mirrors.push(store);
            }
        }
    }
    // Write intent and the full failed snapshot before clearing any diagnostics.
    let audit = crate::audit_store::AuditStore::new(base.join("events.jsonl"));
    if !audit
        .events_for_orb(&orb.id)?
        .iter()
        .any(|saved| saved.id == event.id)
    {
        append_reset_record(audit.events_path(), event)?;
    }
    append_reset_record(&base.join("orbs.jsonl"), orb)?;
    for mirror in mirrors {
        append_reset_record(mirror.path(), orb).map_err(|error| {
            std::io::Error::other(format!(
                "canonical reset saved, but pipeline {} needs repair: {error}",
                mirror.path().display()
            ))
        })?;
    }
    Ok(())
}

fn append_reset_record<T: serde::Serialize>(
    path: &std::path::Path,
    record: &T,
) -> std::io::Result<()> {
    use std::io::Write;
    let mut row = serde_json::to_vec(record).map_err(std::io::Error::other)?;
    row.push(b'\n');
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?;
    file.write_all(&row)?;
    file.sync_data()
}
