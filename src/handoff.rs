use anyhow::Result;
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

pub(crate) fn schema(db: &Connection) -> Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS observed_material (
        day TEXT NOT NULL,fact TEXT NOT NULL,digest TEXT NOT NULL,snapshot_rev INTEGER NOT NULL,
        first_seen_at TEXT NOT NULL,item TEXT NOT NULL,PRIMARY KEY(day,fact,digest));",
    )?;
    Ok(())
}

pub(crate) fn observe(db: &Connection, day: &str, rev: i64, source: &Value) -> Result<()> {
    let at = chrono::Utc::now().to_rfc3339();
    for item in source["facts"].as_array().into_iter().flatten() {
        let Some(id) = item["id"].as_str() else {
            continue;
        };
        let text = serde_json::to_string(item)?;
        let digest = format!(
            "{:x}",
            Sha256::digest(json!([id, item["title"], item["body"]]).to_string())
        );
        db.execute(
            "INSERT OR IGNORE INTO observed_material VALUES (?1,?2,?3,?4,?5,?6)",
            params![day, id, digest, rev, at, text],
        )?;
    }
    Ok(())
}

pub(crate) fn read(db: &Connection, day: &str) -> Result<Vec<Value>> {
    let mut q = db.prepare(
        "SELECT fact,digest,snapshot_rev,first_seen_at,item FROM observed_material
        WHERE day=?1 ORDER BY snapshot_rev,fact,digest",
    )?;
    let rows = q.query_map([day], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, i64>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, String>(4)?,
        ))
    })?;
    let mut track = std::collections::BTreeSet::new();
    let mut out = Vec::new();
    for row in rows {
        let (fact, digest, rev, at, item) = row?;
        let initial = track.insert(fact.clone());
        let item: Value = serde_json::from_str(&item)?;
        out.push(json!({"fact":fact,"digest":digest,"snapshot_revision":rev,"first_seen_at":at,"title":item["title"],
            "status":if initial {"首见"}else{"证据更新"},"recipient":"写手","delivery":"本地收件箱"}));
    }
    Ok(out)
}
