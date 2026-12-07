//! Owner-confirmed local core rollback. Program selection changes; the shared data directory never moves.
use crate::{
    installed::Bundle, installed_version::version, plugin_host::contained, update::atomic_write,
};
use anyhow::{ensure, Context, Result};
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{fs::File, io::Read, path::Path};

const CONTRACT: &str = "workbench-data.v1";

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Pair {
    prior: String,
    current: String,
    schema_sha256: String,
}

fn small(root: &Path, name: &str) -> Result<Option<String>> {
    let path = contained(root, &root.join(name), false)?;
    if !path.exists() {
        return Ok(None);
    }
    let mut value = String::new();
    File::open(path)?.take(2049).read_to_string(&mut value)?;
    ensure!(value.len() <= 2048, "本机回退记录超出限制");
    Ok(Some(value))
}

pub(crate) fn schema(bundle: &Bundle) -> Result<String> {
    let db =
        Connection::open_with_flags(bundle.database_path()?, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let mut r = db.prepare(
        "SELECT type,name,tbl_name,coalesce(sql,'') FROM sqlite_schema
        WHERE substr(name,1,7)<>'sqlite_' ORDER BY type,name",
    )?;
    let mut rows = r.query([])?;
    let mut hash = Sha256::new();
    while let Some(row) = rows.next()? {
        for i in 0..4 {
            hash.update(row.get::<_, String>(i)?.as_bytes());
            hash.update([0]);
        }
    }
    Ok(format!("{:x}", hash.finalize()))
}

fn pair(bundle: &Bundle) -> Result<Option<Pair>> {
    if bundle.release.rollback_contract.as_deref() != Some(CONTRACT) {
        return Ok(None);
    }
    let Some(raw) = small(&bundle.data, "rollback-pair.json")? else {
        return Ok(None);
    };
    let pair: Pair = serde_json::from_str(&raw)?;
    ensure!(
        version(&pair.prior).is_some() && version(&pair.current) > version(&pair.prior),
        "本机回退版本无效"
    );
    Ok(Some(pair))
}

fn load_adjacent(bundle: &Bundle, selected: &str) -> Result<Bundle> {
    ensure!(version(selected).is_some(), "无效的本机版本");
    let own = bundle.root.parent().context("无效的安装目录")?;
    ensure!(
        own.file_name().and_then(|v| v.to_str()) == Some(bundle.release.version.as_str()),
        "当前程序不在版本目录"
    );
    let versions = own.parent().context("无效的版本目录")?;
    let path = contained(versions, &versions.join(selected).join("workbench"), false)?;
    let exe = contained(versions, &path.join("yangmao-ops.exe"), false)?;
    let shell = contained(
        versions,
        &path.parent().unwrap().join("yangmao-ops-shell.exe"),
        false,
    )?;
    ensure!(
        exe.is_file() && shell.is_file(),
        "旧版或保留的 Reader 发行目录缺少程序"
    );
    let other = Bundle::from_args(&[
        "--app-root".into(),
        path.to_str().context("无效的安装目录")?.into(),
        "--data-root".into(),
        bundle.data.to_str().context("无效的数据目录")?.into(),
    ])?;
    ensure!(
        other.release.version == selected
            && other.release.rollback_contract.as_deref() == Some(CONTRACT),
        "该版本未声明相同的保数据回退合同"
    );
    Ok(other)
}

pub(crate) fn save_pair(before: &Bundle, after: &Bundle) -> Result<()> {
    if after.release.rollback_contract.as_deref() != Some(CONTRACT) {
        ensure!(
            before.release.rollback_contract.is_none(),
            "新版移除了稳定版回退合同"
        );
        return Ok(());
    }
    ensure!(
        before.release.rollback_contract.as_deref() == Some(CONTRACT),
        "旧安装版还不支持保数据回退"
    );
    let pair = Pair {
        prior: before.release.version.clone(),
        current: after.release.version.clone(),
        schema_sha256: schema(before)?,
    };
    let path = contained(&before.data, &before.data.join("rollback-pair.json"), false)?;
    atomic_write(&path, &serde_json::to_vec(&pair)?)
}

pub(crate) fn target(bundle: &Bundle) -> Result<Option<String>> {
    let Some(pair) = pair(bundle)? else {
        return Ok(None);
    };
    if pair.current != bundle.release.version
        || small(&bundle.data, "active-version")?
            .as_deref()
            .map(str::trim)
            != Some(pair.current.as_str())
        || schema(bundle)? != pair.schema_sha256
    {
        return Ok(None);
    }
    load_adjacent(bundle, &pair.prior)?;
    Ok(Some(pair.prior))
}

pub(crate) fn apply(bundle: &Bundle, selected: &str) -> Result<()> {
    ensure!(
        target(bundle)?.as_deref() == Some(selected),
        "此旧版未经核验，或业务库结构已变化"
    );
    // Both files are outside versioned programs. The active marker commits the switch.
    #[cfg(windows)]
    {
        let root = bundle
            .root
            .parent()
            .and_then(Path::parent)
            .context("无效的版本目录")?;
        let text = format!("{selected}\n{}\n", bundle.release.version);
        ensure!(
            crate::installed_version::rollback_shell(
                root,
                &bundle.release.version,
                selected,
                &text
            )
            .is_some(),
            "桌面壳无法选择核验过的旧版"
        );
    }
    let override_path = contained(&bundle.data, &bundle.data.join("local-rollback"), false)?;
    atomic_write(
        &override_path,
        format!("{selected}\n{}\n", bundle.release.version).as_bytes(),
    )?;
    let marker = contained(&bundle.data, &bundle.data.join("active-version"), false)?;
    atomic_write(&marker, selected.as_bytes())
}

fn active_override(bundle: &Bundle) -> Result<Option<(String, String)>> {
    let Some(raw) = small(&bundle.data, "local-rollback")? else {
        return Ok(None);
    };
    let Some((stable, suppressed)) = crate::installed_version::rollback_selection(&raw) else {
        return Ok(None);
    };
    if stable != bundle.release.version
        || small(&bundle.data, "active-version")?
            .as_deref()
            .map(str::trim)
            != Some(stable)
    {
        return Ok(None);
    }
    Ok(Some((stable.to_owned(), suppressed.to_owned())))
}

pub(crate) fn suppressed(bundle: &Bundle) -> Result<Option<String>> {
    Ok(active_override(bundle)?.map(|(_, blocked)| blocked))
}

pub(crate) fn reader_bundle(bundle: &Bundle) -> Result<Option<Bundle>> {
    let Some((_, retained)) = active_override(bundle)? else {
        return Ok(None);
    };
    load_adjacent(bundle, &retained).map(Some)
}
