use super::Policy;
use anyhow::{bail, ensure, Context, Result};
use chrono::{FixedOffset, NaiveDateTime, Utc};
use rusqlite::{backup::{Backup, StepResult}, Connection, OpenFlags};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap, fs::{self, File, Metadata, OpenOptions}, io::{Read, Write},
    path::{Component, Path, PathBuf}, process::{Command, Stdio}, time::{Duration, Instant},
};

const ROOT: &str = r"unconfigured/backup";
const MATERIAL: &str = "data/material-library/yangmao.sqlite3";
const OFFERS: &str = "data/free-ai/catalog.sqlite3";
const OPS: &str = "workbench/state/ops.sqlite3";
const MARKER: &str = "yangmao-workbench-backup-v1";
const SQLITE: &[(&str, &str, &[&str])] = &[
    ("material_sqlite",MATERIAL,&["revision"]),
    ("offers_sqlite",OFFERS,&["refs"]),
    ("workbench_sqlite",OPS,&["drafts","draft_versions","role_work","task_runs","snapshots"]),
];

fn local()->FixedOffset {FixedOffset::east_opt(28_800).unwrap()}
fn now()->String {Utc::now().with_timezone(&local()).to_rfc3339()}

#[cfg(windows)]
mod native {
    use super::*;
    use std::{mem::size_of,os::windows::{ffi::OsStrExt, io::AsRawHandle, process::CommandExt},ptr::{null,null_mut}};
    use windows_sys::Win32::{
        Foundation::{CloseHandle, LocalFree, HANDLE, INVALID_HANDLE_VALUE},
        Security::{self as sec, Authorization as auth},
        Storage::FileSystem::{FindClose,FindFirstFileW,GetDiskFreeSpaceExW,GetVolumeInformationW,WIN32_FIND_DATAW},
        System::{JobObjects as jobs,Threading::{GetCurrentProcess,OpenProcessToken,CREATE_NO_WINDOW}},
    };
    struct Handle(HANDLE);
    impl Drop for Handle {fn drop(&mut self){if !self.0.is_null(){unsafe{CloseHandle(self.0)};}}}
    struct Descriptor(sec::PSECURITY_DESCRIPTOR);
    impl Drop for Descriptor {fn drop(&mut self){if !self.0.is_null(){unsafe{LocalFree(self.0)};}}}
    fn wide(p:&Path)->Vec<u16> {p.as_os_str().encode_wide().chain([0]).collect()}
    fn ok(value:i32)->Result<()> {if value==0{Err(std::io::Error::last_os_error().into())}else{Ok(())}}

    pub(super) fn free(p:&Path)->Result<u64>{
        let mut n=0;
        ok(unsafe{GetDiskFreeSpaceExW(wide(p).as_ptr(),&mut n,null_mut(),null_mut())})?;
        Ok(n)
    }

    pub(super) fn junction(p:&Path)->Result<()> {
        let mut info:WIN32_FIND_DATAW=unsafe{std::mem::zeroed()};
        let handle=unsafe{FindFirstFileW(wide(p).as_ptr(),&mut info)};
        if handle==INVALID_HANDLE_VALUE{return Err(std::io::Error::last_os_error().into());}
        unsafe{FindClose(handle)};
        ensure!(info.dwReserved0==0xA0000003,"重定向不是已授权类型的目录联接");
        Ok(())
    }

    pub(super) fn private_acl(p:&Path)->Result<()> {
        let mut system=[0usize; 16];
        let mut fs_name=[0u16;16];
        let volume=wide(Path::new(r"C:\"));
        ok(unsafe{GetVolumeInformationW(volume.as_ptr(),null_mut(),0,null_mut(),null_mut(),null_mut(),fs_name.as_mut_ptr(),16)})?;
        let end=fs_name.iter().position(|&c|c==0).unwrap_or(fs_name.len());
        ensure!(String::from_utf16_lossy(&fs_name[..end]).eq_ignore_ascii_case("NTFS"),"私有备份目标须为 NTFS");
        let mut token=Handle(null_mut());
        ok(unsafe{OpenProcessToken(GetCurrentProcess(),sec::TOKEN_QUERY,&mut token.0)})?;
        let mut len=0;
        unsafe{sec::GetTokenInformation(token.0,sec::TokenUser,null_mut(),0,&mut len)};
        ensure!((1..=4096).contains(&len),"无法读取当前 Windows 用户身份");
        let mut identity=vec![0usize;(len as usize).div_ceil(size_of::<usize>())];
        ok(unsafe{sec::GetTokenInformation(token.0,sec::TokenUser,identity.as_mut_ptr().cast(),len,&mut len)})?;
        let sid=unsafe{(*identity.as_ptr().cast::<sec::TOKEN_USER>()).User.Sid};
        let system_sid=system.as_mut_ptr().cast();
        let mut len=std::mem::size_of_val(&system) as u32;
        ok(unsafe{sec::CreateWellKnownSid(sec::WinLocalSystemSid,null_mut(),system_sid,&mut len)})?;
        let (mut owner,mut acl)=(null_mut(),null_mut());
        let mut sd=Descriptor(null_mut());
        let result=unsafe{auth::GetNamedSecurityInfoW(wide(p).as_ptr(),auth::SE_FILE_OBJECT,
            sec::OWNER_SECURITY_INFORMATION|sec::DACL_SECURITY_INFORMATION,&mut owner,null_mut(),&mut acl,null_mut(),&mut sd.0)};
        if result!=0{bail!(std::io::Error::from_raw_os_error(result as i32));}
        let (mut control,mut rev)=(0,0);
        ok(unsafe{sec::GetSecurityDescriptorControl(sd.0,&mut control,&mut rev)})?;
        ensure!(!owner.is_null()&&!acl.is_null()&&control&sec::SE_DACL_PROTECTED!=0&&unsafe{sec::EqualSid(owner,sid)}!=0,
            "私有备份根的所有者或继承规则不符");
        let mut user_seen=false;
        let mut system_seen=false;
        for index in 0..u32::from(unsafe{(*acl).AceCount}) {
            let mut ace=null_mut();
            ok(unsafe{sec::GetAce(acl,index,&mut ace)})?;
            let allowed=ace.cast::<sec::ACCESS_ALLOWED_ACE>();
            let header=unsafe{(*allowed).Header};
            ensure!(header.AceType==0&&u32::from(header.AceFlags)==(sec::CONTAINER_INHERIT_ACE|sec::OBJECT_INHERIT_ACE),
                "私有备份根的 ACL 出现非约定规则");
            let ace_sid=unsafe{std::ptr::addr_of!((*allowed).SidStart)}.cast_mut().cast();
            let is_user=unsafe{sec::EqualSid(ace_sid,sid)}!=0;
            let is_system=unsafe{sec::EqualSid(ace_sid,system_sid)}!=0;
            ensure!(is_user||is_system,"私有备份根授权给了非约定身份");
            user_seen|=is_user;
            system_seen|=is_system;
        }
        ensure!(user_seen&&system_seen,"私有备份根缺少当前用户或系统的权限记录");
        Ok(())
    }

    pub(super) fn command(cmd:&mut Command, timeout:Duration)->Result<()> {
        let guard=Handle(unsafe{jobs::CreateJobObjectW(null(),null())});
        ensure!(!guard.0.is_null(),"无法建立备份外部命令的进程监护");
        let mut limits:jobs::JOBOBJECT_EXTENDED_LIMIT_INFORMATION=unsafe{std::mem::zeroed()};
        limits.BasicLimitInformation.LimitFlags=jobs::JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        ok(unsafe{jobs::SetInformationJobObject(guard.0,jobs::JobObjectExtendedLimitInformation,
            std::ptr::addr_of!(limits).cast(),size_of::<jobs::JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32)})?;
        let mut p=cmd.creation_flags(CREATE_NO_WINDOW).spawn()?;
        if let Err(e)=ok(unsafe{jobs::AssignProcessToJobObject(guard.0,p.as_raw_handle().cast())}){
            let _=p.kill();let _=p.wait();
            return Err(e).context("无法监护 D1 导出进程");
        }
        let deadline=Instant::now()+timeout;
        loop {
            if let Some(status)=p.try_wait()?{
                ensure!(status.success(),"D1 导出失败（{status}）；详见本班私有日志");
                return Ok(());
            }
            if Instant::now()>=deadline {
                unsafe{jobs::TerminateJobObject(guard.0,1)};
                let _=p.wait();
                bail!("D1 导出超时；同班不重试");
            }
            std::thread::sleep(Duration::from_millis(250));
        }
    }
}

#[cfg(not(windows))]
mod native {
    use super::*;
    pub(super) fn free(_: &Path)->Result<u64>{bail!("备份当前仅支持本机 Windows")}
    pub(super) fn junction(_: &Path)->Result<()>{bail!("备份当前仅支持本机 Windows")}
    pub(super) fn private_acl(_: &Path)->Result<()>{bail!("备份当前仅支持本机 Windows")}
    pub(super) fn command(_: &mut Command,_:Duration)->Result<()>{bail!("备份当前仅支持本机 Windows")}
}

fn redirected(meta:&Metadata)->bool {
    #[cfg(windows)] {use std::os::windows::fs::MetadataExt;meta.file_attributes()&0x400!=0}
    #[cfg(not(windows))] {meta.file_type().is_symlink()}
}
fn regular(path:&Path,dir:bool)->Result<Metadata>{
    let info=fs::symlink_metadata(path).with_context(||format!("无法读到 {}",path.display()))?;
    ensure!(!redirected(&info)&&if dir{info.is_dir()}else{info.is_file()},"拒绝重定向或非预期类型：{}",path.display());
    Ok(info)
}
fn root()->Result<PathBuf>{
    let p=PathBuf::from(ROOT);
    regular(&p,true)?;
    let absolute=p.canonicalize()?;
    #[cfg(windows)]
    ensure!(absolute.to_string_lossy().eq_ignore_ascii_case(&format!(r"\\?\{ROOT}")),"私有备份根解析到非预期位置");
    Ok(absolute)
}
pub(super) fn available_bytes()->Result<u64>{native::free(&root()?)}

fn try_lease(root:&Path)->Result<Option<File>>{
    let path=root.join(".backup.lock");
    if path.try_exists()? {regular(&path,false)?;}
    let file=OpenOptions::new().create(true).truncate(false).read(true).write(true).open(&path)?;
    match file.try_lock(){Ok(())=>Ok(Some(file)),Err(std::fs::TryLockError::WouldBlock)=>Ok(None),Err(e)=>Err(e.into())}
}

pub(super) fn with_idle_root()->Result<()> {
    let root=root()?;
    native::private_acl(&root)?;
    let _lock=try_lease(&root)?.context("原备份尚在执行，不能交接")?;
    Ok(())
}

fn space(root:&Path,p:&Policy,bytes:u64)->Result<u64> {
    let free=native::free(root)?;
    ensure!(free>=p.minimum().saturating_add(bytes),"G 盘可用 {free} 字节，写入 {bytes} 字节将低于保留空间阈值");
    Ok(free)
}

fn stamp(value:&str)->bool {
    value.get(..15).is_some_and(|s|NaiveDateTime::parse_from_str(s,"%Y%m%d-%H%M%S").is_ok()) &&
        value.get(15..).is_some_and(|suffix|suffix.is_empty()||suffix.strip_prefix('-').is_some_and(|s|!s.is_empty()&&s.bytes().all(|b|b.is_ascii_digit())))
}
fn read_json(path:&Path,cap:u64)->Result<Value> {
    ensure!(regular(path,false)?.len()<=cap,"回执超过大小限制");
    Ok(serde_json::from_reader(File::open(path)?.take(cap+1))?)
}
fn write_json(path:&Path,v:&Value)->Result<()> {
    let mut f=File::create_new(path)?;
    serde_json::to_writer(&mut f,v)?;
    f.write_all(b"\n")?;
    f.sync_all()?;
    Ok(())
}
fn dated(root:&Path)->Result<Vec<(String,PathBuf,bool)>> {
    let mut rows=Vec::new();
    for entry in fs::read_dir(root)? {
        let entry=entry?;
        let name=entry.file_name();
        let Some(name)=name.to_str() else{continue};
        let partial=name.strip_prefix('.').and_then(|s|s.strip_suffix(".incomplete"));
        let key=partial.unwrap_or(name);
        if stamp(key){
            let path=entry.path();
            regular(&path,true)?;
            rows.push((key.to_owned(),path,partial.is_some()));
        }
    }
    rows.sort_by(|a,b|b.0.cmp(&a.0));
    Ok(rows)
}
fn successful(rows:&[(String,PathBuf,bool)])->impl Iterator<Item=(&String,&PathBuf,Value)> {
    rows.iter().filter_map(|(key,path,partial)|{
        if *partial{return None;}
        let v=read_json(&path.join("SUCCESS.json"),64*1024).ok()?;
        (v["status"]=="success").then_some((key,path,v))
    })
}

pub(super) fn receipt_for(id:i64,day:&str)->Result<Option<Value>> {
    let prefix=day.replace('-',"");
    let root=root()?;
    native::private_acl(&root)?;
    let rows=dated(&root)?;
    let mut found=None;
    for (name,path,partial) in rows {
        if !name.starts_with(&prefix){continue;}
        let file=if partial{"FAILED.json"}else{"SUCCESS.json"};
        if let Ok(v)=read_json(&path.join(file),64*1024){
            if v["engine"]==MARKER&&v["workbench_run_id"]==id&&v["business_day"]==day&&
                v["status"]==if partial{"failed"}else{"success"}{
                ensure!(found.is_none(),"同班存在多份声称属于工作台的回执");
                found=Some(v);
            }
        }
    }
    Ok(found)
}

fn path_safe(p:&Path)->bool {!p.as_os_str().is_empty()&&p.components().all(|c|matches!(c,Component::Normal(_)))}
fn logical(p:&Path)->String {p.to_string_lossy().replace('\\',"/")}
fn scope_of(rel:&Path)->&'static str {
    if rel.starts_with("video")||rel.starts_with("frames"){"video_projects"}
    else if rel.starts_with("data/material-library")||rel.starts_with("brand"){ "material_files" }
    else {"site_workspace"}
}
fn sqlite_path(rel:&Path)->bool {
    let rel=logical(rel);
    [MATERIAL,OFFERS].iter().any(|p|rel==*p||rel.strip_prefix(p).is_some_and(|s|matches!(s,"-wal"|"-shm"|"-journal")))
}
fn excluded(path:&Path,info:&Metadata)->bool {
    let name=path.file_name().unwrap_or_default().to_string_lossy().to_ascii_lowercase();
    if info.is_dir()&&matches!(name.as_str(),".git"|"node_modules"|".wrangler"|"__pycache__"|"browser-profiles"|"profiles"|"user data"|"firefox-x-profile"){
        return true;
    }
    matches!(name.as_str(),"cookies"|"cookies.sqlite"|"cookies.sqlite-wal"|"cookies.sqlite-shm"|"logins.json"|"key4.db"|"login data"|"local state"|"storage-state.json"|"storagestate.json")
}

fn read_links(site:&Path)->Result<BTreeMap<PathBuf,PathBuf>> {
    let path=site.join("scripts/backup-media-links.json");
    ensure!(path.canonicalize()?==path,"媒体目录登记文件被重定向");
    let raw: BTreeMap<PathBuf,PathBuf>=serde_json::from_value(read_json(&path,64*1024)?)?;
    for (rel,target) in &raw {
        ensure!(path_safe(rel)&&rel.starts_with("video/episodes")&&
            target.strip_prefix(r"unconfigured/video").is_ok_and(path_safe),"媒体目录登记越出授权范围");
    }
    Ok(raw)
}

fn checked_link(path:&Path,rel:&Path,links:&BTreeMap<PathBuf,PathBuf>)->Result<PathBuf> {
    native::junction(path)?;
    let media_root=Path::new(r"unconfigured/media/workspace");
    let voice_root=Path::new(r"unconfigured/video");
    let (base,suffix)=if let Some(target)=links.get(rel){ (voice_root,target.strip_prefix(voice_root)?) }else{(media_root,rel)};
    regular(base,true)?;
    let mut expected=base.canonicalize()?;
    ensure!(expected.to_string_lossy().eq_ignore_ascii_case(&format!(r"\\?\{}",base.display())),"媒体根目录被重定向");
    for dir in suffix {expected.push(dir);regular(&expected,true)?;}
    let link=fs::read_link(path)?;
    ensure!(link.is_absolute()&&link.canonicalize()?==expected&&path.canonicalize()?==expected,"未登记或已改指的目录联接：{}",rel.display());
    Ok(expected)
}

fn enumerate(physical:&Path,rel:&Path,policy:&Policy,links:&BTreeMap<PathBuf,PathBuf>,files:&mut BTreeMap<PathBuf,(PathBuf,Metadata)>)->Result<()> {
    for entry in fs::read_dir(physical)? {
        let entry=entry?;
        let relative=rel.join(entry.file_name());
        let path=entry.path();
        let info=fs::symlink_metadata(&path)?;
        if excluded(&relative,&info)||sqlite_path(&relative){continue;}
        let selected=policy.has(scope_of(&relative));
        let material_branch=relative==Path::new("data")&&policy.has("material_files");
        if !selected&&!material_branch{continue;}
        if redirected(&info){
            let validated=checked_link(&path,&relative,links).with_context(||format!("目录联接不在登记范围：{}",relative.display()))?;
            enumerate(&validated,&relative,policy,links,files)?;
        } else if info.is_dir() {
            enumerate(&path,&relative,policy,links,files)?;
        } else {
            ensure!(info.is_file(),"拒绝非普通文件：{}",relative.display());
            files.insert(relative,(path,info));
        }
    }
    Ok(())
}

fn digest(path:&Path)->Result<String> {
    let mut hasher=Sha256::new();
    std::io::copy(&mut File::open(path)?,&mut hasher)?;
    Ok(format!("{:x}",hasher.finalize()))
}

fn comparable(meta:&Metadata)->Result<(u64,std::time::SystemTime)> {Ok((meta.len(),meta.modified()?))}
fn confined_existing(base:&Path,rel:&Path)->Result<PathBuf>{
    ensure!(path_safe(rel),"快照相对路径不合法");
    let mut at=base.to_path_buf();
    let mut parts=rel.iter().peekable();
    while let Some(key)=parts.next(){at.push(key);regular(&at,parts.peek().is_some())?;}
    ensure!(at.canonicalize()?==at,"文件不在原快照目录内");
    Ok(at)
}

fn workspace(site:&Path,root:&Path,stage:&Path,former:Option<&Path>,p:&Policy)->Result<(Map<String,Value>,Map<String,Value>)>{
    let links=read_links(site)?;
    let work=stage.join("workspace");
    let mut files=BTreeMap::new();
    enumerate(site,Path::new(""),p,&links,&mut files)?;
    let old=former.and_then(|dir| {
        let path=dir.join("workspace");
        regular(&path,true).ok()?;
        Some(path)
    });
    let mut records=Map::new();
    for (relative,(source,info)) in &files {
        let target=work.join(relative);
        let version=comparable(info)?;
        ensure!(source.canonicalize()?==*source,"文件目录在备份期间被重定向：{}",relative.display());
        let hash=digest(source).with_context(||format!("读取工作区文件 {}",relative.display()))?;
        ensure!(comparable(&regular(source,false)?)?==version,"工作区文件在读取中改变：{}",relative.display());
        fs::create_dir_all(target.parent().context("文件无目标目录")?)?;
        let baseline=old.as_deref().and_then(|base|confined_existing(base,relative).ok())
            .filter(|former|regular(former,false).is_ok_and(|m|m.len()==version.0));
        let mut shared=false;
        if let Some(original)=baseline {
            let prior=comparable(&regular(&original,false)?)?;
            if digest(&original)?==hash&&comparable(&regular(&original,false)?)?==prior&&fs::hard_link(&original,&target).is_ok(){shared=true;}
        }
        if !shared{
            space(root,p,info.len())?;
            let mut out=File::create_new(&target)?;
            std::io::copy(&mut File::open(source)?,&mut out).with_context(||format!("复制 {}",relative.display()))?;
            out.set_modified(version.1)?;
            out.sync_all()?;
        }
        ensure!(comparable(&regular(source,false)?)?==version&&digest(&target)?==hash,"备份文件与原件不符：{}",relative.display());
        records.insert(logical(relative),json!({"scope":scope_of(relative),"bytes":info.len(),"sha256":hash,"shared":shared}));
    }
    let mut seen=BTreeMap::new();
    enumerate(site,Path::new(""),p,&links,&mut seen)?;
    ensure!(files.keys().eq(seen.keys())&&files.iter().all(|(k,(p,v))|seen.get(k)
        .is_some_and(|(q,m)|p==q&&comparable(v).ok().zip(comparable(m).ok()).is_some_and(|(a,b)|a==b))),
        "工作区在备份期间改变；保留上次成功，不在本班重跑");
    let mut restored=Map::new();
    for scope in ["site_workspace","material_files","video_projects"] {
        if !p.has(scope){continue;}
        let (name,receipt)=records.iter().find(|(_,v)|v["scope"]==scope).with_context(||format!("已选范围 {scope} 没有可核文件"))?;
        let actual=digest(&confined_existing(&work,Path::new(name))?)?;
        ensure!(receipt["sha256"]==actual,"样本回读不符：{name}");
        restored.insert(name.clone(),actual.into());
    }
    Ok((records,restored))
}

fn db_read(path:&Path)->Result<Connection> {
    regular(path,false)?;
    let db=Connection::open_with_flags(path,OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    db.busy_timeout(Duration::from_secs(5))?;
    Ok(db)
}

fn integrity(c:&Connection)->Result<()> {
    let mut stmt=c.prepare("PRAGMA integrity_check")?;
    let data=stmt.query_map([],|r|r.get::<_,String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
    ensure!(data==["ok"],"SQLite 完整性校验失败");
    Ok(())
}
fn db_counts(c:&Connection,tables:&[&str])->Result<BTreeMap<String,u64>> {
    let mut counts=BTreeMap::new();
    for table in tables {
        let n=c.query_row(&format!("SELECT count(*) FROM {table}"),[],|r|r.get::<_,u64>(0))?;
        counts.insert((*table).to_owned(),n);
    }
    Ok(counts)
}
fn ops_samples(c:&Connection)->Result<BTreeMap<&'static str,Value>> {
    const SAMPLES:&[(&str,&str)]=&[
        ("draft_version","SELECT json_object('day',day,'fact',fact,'channel',channel,'revision',rev), json_array(title,body,saved_at) FROM draft_versions ORDER BY saved_at DESC,day,fact,channel,rev DESC LIMIT 1"),
        ("role_work","SELECT json_object('id',id,'day',day,'kind',kind,'state',state), json_array(request_key,title,brief,fact,assignee,recipient,result,artifact) FROM role_work ORDER BY id DESC LIMIT 1"),
        ("task_run","SELECT json_object('id',id,'task',task,'day',business_day,'status',status), json_array(due,version,enabled,started,finished,reason,body) FROM task_runs ORDER BY id DESC LIMIT 1"),
    ];
    use rusqlite::OptionalExtension;
    let mut result=BTreeMap::new();
    for &(key,sql) in SAMPLES {
        let raw=c.query_row(sql,[],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?))).optional()?;
        let value=if let Some((identity,raw))=raw {
            let mut v:Value=serde_json::from_str(&identity)?;
            v["record_sha256"]=format!("{:x}",Sha256::digest(raw.as_bytes())).into();
            v
        } else { Value::Null };
        result.insert(key,value);
    }
    Ok(result)
}

fn sqlite_snapshot(source:&Path,target:&Path,root:&Path,p:&Policy,tables:&[&str],is_ops:bool)->Result<Value> {
    let source_info=regular(source,false)?;
    let wal=source.with_file_name(format!("{}-wal",source.file_name().unwrap_or_default().to_string_lossy()));
    let wal_size=if wal.try_exists()?{regular(&wal,false)?.len()}else{0};
    space(root,p,source_info.len().saturating_add(wal_size))?;
    fs::create_dir_all(target.parent().context("数据库的快照目录无效")?)?;
    let original=db_read(source)?;
    original.execute_batch("BEGIN")?;
    let original_counts=db_counts(&original,tables)?;
    if !is_ops {ensure!(original_counts.values().all(|n|*n>0),"原栏目数据库为空");}
    let sample=if is_ops{ops_samples(&original)?}else{BTreeMap::new()};
    let mut copy=Connection::open(target)?;
    let deadline=Instant::now()+Duration::from_secs(120);
    {
        let backup=Backup::new(&original,&mut copy)?;
        loop {
            ensure!(Instant::now()<deadline,"SQLite 在线备份超时；不重跑本班");
            if let StepResult::Done=backup.step(256)? {break;}
            std::thread::sleep(Duration::from_millis(25));
        }
    }
    drop(copy);
    original.execute_batch("ROLLBACK")?;
    drop(original);
    let restored=db_read(target)?;
    integrity(&restored)?;
    let counts=db_counts(&restored,tables)?;
    ensure!(original_counts==counts,"恢复 SQLite 后统计与原读取快照不符");
    if is_ops {ensure!(sample==ops_samples(&restored)?,"运营库稿件、原单或班次抽查不符");}
    drop(restored);
    Ok(json!({"counts":counts,"examples":sample,"sha256":digest(target)?,"integrity":"ok"}))
}

fn export_d1(site:&Path,root:&Path,stage:&Path,p:&Policy)->Result<PathBuf>{
    let cli=site.join("node_modules/wrangler/bin/wrangler.js");
    regular(&cli,false).context("项目锁定的 Wrangler 不可用")?;
    ensure!(cli.canonicalize()?==cli,"项目 Wrangler 被重定向");
    space(root,p,0)?;
    let output=stage.join("production.sql");
    let node=Path::new(r"C:\Program Files\nodejs\node.exe");
    regular(node,false).context("本机 Node.js（仅用来执行官方 Wrangler）不可用")?;
    let log=File::create_new(stage.join("d1-export.log"))?;
    let mut process=Command::new(node);
    process.current_dir(site).arg(cli).args(["d1","export","yangmao","--remote","--output"]).arg(&output)
        .env("CI","true").env("WRANGLER_SEND_METRICS","false").stdin(Stdio::null()).stderr(log.try_clone()?).stdout(log);
    native::command(&mut process,Duration::from_secs(300))?;
    ensure!(regular(&output,false)?.len()>0,"D1 未生成可恢复的 SQL");
    Ok(output)
}

fn restore_d1(sql:&Path)->Result<(u64,u64)> {
    let cap=512*1024*1024;
    ensure!(regular(sql,false)?.len()<=cap,"D1 原导出超出安全恢复内存界限");
    let mut text=String::new();
    File::open(sql)?.take(cap+1).read_to_string(&mut text)?;
    ensure!(text.len() as u64<=cap,"D1 原导出超出安全恢复内存界限");
    let db=Connection::open_in_memory()?;
    db.execute_batch(text.trim_start_matches('\u{feff}')).context("D1 SQL 恢复失败")?;
    integrity(&db)?;
    let posts=db.query_row("SELECT count(*) FROM posts",[],|r|r.get::<_,u64>(0))?;
    let published=db.query_row("SELECT count(*) FROM posts WHERE published=1",[],|r|r.get::<_,u64>(0))?;
    ensure!(posts>0&&published<=posts,"D1 恢复后文章口径无效");
    Ok((posts,published))
}

fn verified_tree(dir:&Path)->Result<()> {
    regular(dir,true)?;
    for entry in fs::read_dir(dir)?{
        let item=entry?.path();
        let info=fs::symlink_metadata(&item)?;
        ensure!(!redirected(&info),"保留期清理遇到重定向，保留该快照");
        if info.is_dir(){verified_tree(&item)?;}else{ensure!(info.is_file(),"保留期清理发现非普通文件");}
    }
    Ok(())
}

fn retention(root:&Path,current:&Path,previous:Option<&Path>,keep:u32)->Result<Vec<String>> {
    let rows=dated(root)?;
    let mut removed=Vec::new();
    for (name,dir,_) in successful(&rows).filter(|(_,_,v)|v["engine"]==MARKER).skip(keep as usize) {
        if dir==current||previous.is_some_and(|p|p==dir){continue;}
        ensure!(dir.is_absolute()&&dir.parent()==Some(root)&&dir.canonicalize()?==*dir,"拒绝清理未验证的快照路径");
        verified_tree(dir)?;
        fs::remove_dir_all(dir)?;
        removed.push(name.clone());
    }
    Ok(removed)
}

pub(super) fn run(db:&Path,site:&Path,id:i64,day:&str,p:&Policy,mut event:impl FnMut(&str,Value)->Result<()>)->Result<Value> {
    let root=root()?;
    native::private_acl(&root).context("检查私有备份位置和权限")?;
    let Some(_lease)=try_lease(&root)? else{
        return Ok(json!({"status":"skipped","step":"shared_backup_lock","summary":"原私有备份正在运行，本班未启动第二份"}));
    };
    let clock=Utc::now().with_timezone(&local());
    ensure!(clock.date_naive().to_string()==day,"业务日已越过，不补开旧班");
    let rows=dated(&root)?;
    let prefix=clock.format("%Y%m%d").to_string();
    if let Some((stamp,_,partial))=rows.iter().find(|(name,_,_)|name.starts_with(&prefix)){
        return Ok(json!({"status":"skipped","step":"existing_daily_snapshot","summary":"同业务日已有启动或终态原件，本班不重跑",
            "snapshot":stamp,"incomplete":partial}));
    }
    let previous=successful(&rows).next().map(|(date,path,v)|(date.clone(),path.clone(),v["completed_at"].clone()));
    let key=clock.format("%Y%m%d-%H%M%S").to_string();
    let final_dir=root.join(&key);
    let stage=root.join(format!(".{key}.incomplete"));
    ensure!(!final_dir.try_exists()?,"快照目标已存在，不覆盖");
    fs::create_dir(&stage)?;
    let mut phase="space_preflight";
    let mut item=None;
    let started=Instant::now();
    let previous_name=previous.as_ref().map(|v|&v.0);
    let previous_success=previous.as_ref().map(|(name,_,at)|json!({"snapshot":name,"completed_at":at}));
    let run=(||->Result<Value>{
        let before=space(&root,p,0)?;
        event(phase,json!({"scope":p.scopes,"space_available_bytes":before,"snapshot":key,"previous_snapshot":previous_name}))?;
        let mut all_dbs=Map::new();
        let mut sqlite_counts=Map::new();
        for &(scope,filename,tables) in SQLITE {
            if !p.has(scope){continue;}
            phase="backup_and_restore_sqlite";
            item=Some(filename);
            event(phase,json!({"scope":scope,"item":filename}))?;
            let source=if scope=="workbench_sqlite"{db.to_path_buf()}else{confined_existing(site,Path::new(filename))?};
            let to=if scope=="workbench_sqlite"{stage.join(filename)}else{stage.join("workspace").join(filename)};
            let mut result=sqlite_snapshot(&source,&to,&root,p,tables,scope=="workbench_sqlite")?;
            result["path"]=logical(to.strip_prefix(&stage)?).into();
            if tables.len()==1 {sqlite_counts.insert(filename.to_owned(),result["counts"][tables[0]].clone());}
            all_dbs.insert(filename.to_owned(),result);
        }
        phase="capture_workspace";
        item=None;
        event(phase,json!({"scopes":p.scopes.iter().filter(|s|matches!(s.as_str(),"site_workspace"|"material_files"|"video_projects")).collect::<Vec<_>>()}))?;
        let (files,samples)=if ["site_workspace","material_files","video_projects"].iter().any(|s|p.has(s)){
            workspace(site,&root,&stage,previous.as_ref().map(|v|v.1.as_path()),p)?
        }else{(Map::new(),Map::new())};
        let mut d1=Value::Null;
        if p.has("production_d1"){
            phase="export_production_d1";
            item=Some("production.sql");
            event(phase,json!({"scope":"production_d1","item":item}))?;
            let sql=export_d1(site,&root,&stage,p)?;
            phase="restore_production_d1";
            event(phase,json!({"scope":"production_d1","item":item}))?;
            let (posts,published)=restore_d1(&sql)?;
            d1=json!({"posts":posts,"published_posts":published,"sha256":digest(&sql)?,"bytes":regular(&sql,false)?.len()});
        }
        phase="finalize_snapshot";
        item=None;
        event(phase,json!({"snapshot":key,"verified_databases":all_dbs.len()}))?;
        let count=files.len();
        let shared=files.values().filter(|v|v["shared"]==true).count();
        write_json(&stage.join("files.json"),&Value::Object(files))?;
        let receipt=json!({"status":"success","summary":format!("已核验快照 {key}：{count} 个工作区文件；已选数据库恢复核对通过"),
            "phase":phase,"engine":MARKER,"workbench_run_id":id,"business_day":day,"snapshot":key,"completed_at":now(),
            "previous_snapshot":previous_name,"last_success_before_run":previous_success,"policy":p,"workspace_files":count,"shared_files":shared,
            "sqlite_integrity":if all_dbs.is_empty(){Value::Null}else{"ok".into()},"sqlite_restored_counts":sqlite_counts,"restored_databases":all_dbs,
            "d1_restored_posts":d1["posts"],"d1_restored_published_posts":d1["published_posts"],"d1_sql_sha256":d1["sha256"],
            "d1_sql_bytes":d1["bytes"],"restored_file_sha256":samples,"elapsed_seconds":started.elapsed().as_secs(),
            "free_bytes_before":before,"free_bytes_after":native::free(&root)?,"receipt":format!("{key}/SUCCESS.json")});
        write_json(&stage.join("SUCCESS.json"),&receipt)?;
        fs::rename(&stage,&final_dir)?;
        Ok(receipt)
    })();
    match run {
        Ok(mut receipt)=>{
            receipt["retention"]=match retention(&root,&final_dir,previous.as_ref().map(|v|v.1.as_path()),p.retention_count){
                Ok(removed)=>json!({"status":"applied","removed":removed}),
                Err(e)=>json!({"status":"needs_attention","reason":format!("{e:#}")}),
            };
            Ok(receipt)
        }
        Err(error)=>{
            let v=json!({"status":"failed","engine":MARKER,"workbench_run_id":id,"business_day":day,"snapshot":key,
                "time":now(),"phase":phase,"item":item,"reason":format!("{error:#}"),"summary":format!("备份在 {phase} 停止；不重做本班"),
                "previous_snapshot":previous_name,"last_success_before_run":previous_success,"policy":p,"receipt":format!(".{key}.incomplete/FAILED.json")});
            if let Err(e)=write_json(&stage.join("FAILED.json"),&v){
                return Ok(json!({"status":"failed","phase":phase,"item":item,"reason":format!("{error:#}"),
                    "summary":"本班备份失败，且未能写入失败原件；同班不重做","receipt_error":e.to_string(),"last_success_before_run":previous_success}));
            }
            Ok(v)
        }
    }
}
