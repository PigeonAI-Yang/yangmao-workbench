use anyhow::{bail, ensure, Context, Result};
use rusqlite::{Connection, OpenFlags};
use serde::Deserialize;
use std::{
    fs::{self, File, OpenOptions},
    path::{Path, PathBuf},
};

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Release {
    schema_version: u32,
    pub(crate) version: String,
    pub(crate) reader_version: String,
    #[serde(default)]
    pub(crate) rollback_contract: Option<String>,
}
#[derive(Clone)]
pub(crate) struct Bundle {
    pub(crate) root: PathBuf,
    pub(crate) data: PathBuf,
    pub(crate) release: Release,
}
fn version(s: &str) -> bool {
    s.split('.').count() == 3
        && s.split('.')
            .all(|p| !p.is_empty() && p.len() <= 9 && p.bytes().all(|b| b.is_ascii_digit()))
}
fn absolute(raw: Option<&str>, name: &str) -> Result<PathBuf> {
    let path = PathBuf::from(raw.with_context(|| format!("缺少 {name}"))?);
    ensure!(path.is_absolute(), "{name} 必须是绝对目录");
    Ok(path)
}
impl Bundle {
    pub(crate) fn from_args(args: &[String]) -> Result<Self> {
        ensure!(
            args.iter()
                .filter(|a| a.starts_with("--"))
                .all(|a| matches!(
                    a.as_str(),
                    "--installed" | "--app-root" | "--data-root" | "--port"
                )),
            "安装版启动不接受旧环境或任务时钟参数"
        );
        let root = absolute(crate::opt(args, "--app-root"), "--app-root")?.canonicalize()?;
        let metadata = crate::plugin_host::contained(&root, &root.join("bundle.json"), false)?;
        let release: Release =
            serde_json::from_slice(&fs::read(metadata).context("缺少安装版 bundle.json")?)?;
        ensure!(
            release.schema_version == 1
                && version(&release.version)
                && version(&release.reader_version)
                && release
                    .rollback_contract
                    .as_deref()
                    .is_none_or(|c| c == "workbench-data.v1"),
            "发行清单无效"
        );
        for input in ["assets/index.html", "runtime/python.exe", "runtime/uv.exe"] {
            let file = crate::plugin_host::contained(&root, &root.join(input), false)?;
            ensure!(file.is_file(), "安装版缺少发行文件：{input}");
        }
        ensure!(
            crate::plugin_host::contained(&root, &root.join("site/docs/operations"), false)?
                .is_dir(),
            "安装版缺少工作台站点文档目录"
        );
        let reader = root
            .join("plugins")
            .join(crate::plugin_host::READER)
            .join(&release.reader_version);
        for input in [
            "plugin.json",
            "scripts/reader_preflight.py",
            "src/pyaireader/sidecar.py",
        ] {
            ensure!(
                crate::plugin_host::contained(&root, &reader.join(input), false)?.is_file(),
                "安装版缺少必装 Reader 文件：{input}"
            );
        }
        let data = absolute(crate::opt(args, "--data-root"), "--data-root")?;
        // The parent must already exist. Resolve aliases before creating anything.
        let parent = data.parent().context("数据目录不能是磁盘根")?;
        let name = data.file_name().context("数据目录名称无效")?;
        let data = parent.canonicalize()?.join(name);
        ensure!(
            !data.starts_with(&root) && !root.starts_with(&data),
            "程序与数据目录必须分开"
        );
        let parent = data.parent().context("缺少数据父目录")?;
        let data = crate::plugin_host::contained(parent, &data, true)?.canonicalize()?;
        ensure!(
            !data.starts_with(&root) && !root.starts_with(&data),
            "程序与数据目录必须分开"
        );
        Ok(Self {
            root,
            data,
            release,
        })
    }
    pub(crate) fn lease(&self) -> Result<File> {
        let lock =
            crate::plugin_host::contained(&self.data, &self.data.join("installed.lock"), false)?;
        let lease = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(lock)?;
        lease.try_lock().context("此安装数据目录的工作台已在运行")?;
        Ok(lease)
    }
    pub(crate) fn database_path(&self) -> Result<PathBuf> {
        let db = crate::plugin_host::contained(&self.data, &self.data.join("ops.sqlite3"), false)?;
        ensure!(!crate::daily_database(&db), "安装版拒绝使用开发机日常库");
        Ok(db)
    }
    pub(crate) fn prepare_database(&self) -> Result<(PathBuf, File)> {
        let lease = self.lease()?;
        let db = self.database_path()?;
        if !db.exists() {
            let seed = crate::plugin_host::contained(
                &self.root,
                &self.root.join("seed/ops.sqlite3"),
                false,
            )?;
            ensure!(
                ["-wal", "-shm", "-journal"]
                    .iter()
                    .all(|suffix| !seed.with_file_name(format!("ops.sqlite3{suffix}")).exists()),
                "初始库必须先正常关闭并完成检查点"
            );
            verify_database(&seed).context("未提供可用的初始库，未创建空库")?;
            let temp = crate::plugin_host::contained(
                &self.data,
                &self.data.join(format!(".seed-{}.tmp", std::process::id())),
                false,
            )?;
            let mut f = OpenOptions::new()
                .create_new(true)
                .write(true)
                .open(&temp)?;
            let copy = (|| -> Result<()> {
                std::io::copy(&mut File::open(seed)?, &mut f)?;
                f.sync_all()?;
                drop(f);
                verify_database(&temp)?;
                fs::hard_link(&temp, &db).context("无法原样写入初始库；已有数据库不会被覆盖")?;
                Ok(())
            })();
            let _ = fs::remove_file(temp);
            copy?;
        }
        verify_database(&db).context("已有库无效，未覆盖")?;
        Ok((db, lease))
    }
}
fn verify_database(path: &Path) -> Result<()> {
    let c = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let integrity: String = c.query_row("PRAGMA quick_check(1)", [], |r| r.get(0))?;
    ensure!(integrity == "ok", "SQLite 完整性检查未通过");
    let available:bool=c.query_row("SELECT EXISTS(SELECT 1 FROM snapshots WHERE CASE WHEN json_valid(body) THEN json_type(body)='object' ELSE 0 END AND day GLOB '????-??-??')",[],|r|r.get(0))?;
    if !available {
        bail!("缺少可读的工作台起始快照");
    }
    Ok(())
}
