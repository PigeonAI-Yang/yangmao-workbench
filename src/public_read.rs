use anyhow::{ensure, Context, Result};
use chrono::{DateTime, FixedOffset, NaiveDate, Utc};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    borrow::Cow,
    collections::BTreeSet,
    fs, io::{self, Read},
    path::Path,
    ptr::{null, null_mut},
    thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::Networking::WinHttp::*;

const MAX: usize = 1024 * 1024;
pub(crate) struct Handle(pub(crate) *mut std::ffi::c_void);
impl Handle {
    pub(crate) fn checked(p: *mut std::ffi::c_void) -> io::Result<Self> {
        if p.is_null() {
            Err(io::Error::last_os_error())
        } else {
            Ok(Self(p))
        }
    }
}
impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            WinHttpCloseHandle(self.0);
        }
    }
}
pub(crate) fn ok(v: i32) -> io::Result<()> {
    if v == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}
pub(crate) fn utf16(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Source {
    id: String,
    url: String,
    markers: Vec<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Plan {
    date: String,
    sources: Vec<Source>,
}

struct Address<'a> {
    host: &'a str,
    port: u16,
    uri: &'a str,
    fixture: bool,
}
impl Address<'_> {
    fn origin(&self) -> String {
        if self.fixture {
            format!("{}:{}", self.host, self.port)
        } else {
            self.host.to_ascii_lowercase()
        }
    }
}
fn address(url: &str, fixture: bool) -> Result<Address<'_>> {
    ensure!(
        !url.bytes().any(|b| b <= 32 || b >= 127) && !url.contains(['#', '\\', '@']),
        "网址含不允许的字符"
    );
    let scheme = if fixture { "http://" } else { "https://" };
    let rest = url
        .strip_prefix(scheme)
        .context("网址协议不符合本次读取模式")?;
    let slash = rest.find('/').context("请提供明确的公开路径")?;
    let (authority, uri) = rest.split_at(slash);
    let (host, port) = if fixture {
        let (a, b) = authority
            .split_once(':')
            .context("夹具必须使用本机显式端口")?;
        ensure!(a == "127.0.0.1", "夹具只能接本机回环");
        (a, b.parse::<u16>()?)
    } else {
        ensure!(
            !authority.is_empty()
                && authority.contains('.')
                && authority
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
                && authority.parse::<std::net::IpAddr>().is_err(),
            "公开读取仅接受明确的 HTTPS 域名"
        );
        (authority, 443)
    };
    Ok(Address {
        host,
        port,
        uri,
        fixture,
    })
}

struct Capture {
    status: u32,
    body: Vec<u8>,
    truncated: bool,
    encoding: Option<String>,
}

fn content_encoding(request:&Handle)->Option<String> {
    let mut buf=[0u16;128];
    let mut size=(buf.len()*2) as u32;
    let found=unsafe { WinHttpQueryHeaders(request.0,WINHTTP_QUERY_CONTENT_ENCODING, null(),
        buf.as_mut_ptr().cast(),&mut size,null_mut()) };
    if found==0||size as usize>buf.len()*2{return None;}
    let value=String::from_utf16(&buf[..size as usize/2]).ok()?;
    let value=value.trim_matches('\0').trim().to_ascii_lowercase();
    (!value.is_empty()&&value.bytes().all(|b|b.is_ascii_alphanumeric()||matches!(b,b'-'|b'_'|b','|b' '))).then_some(value)
}

pub(crate) fn w1_text<'a>(body:&'a [u8],encoding:Option<&str>)->Result<Cow<'a,str>> {
    let coding=match encoding.unwrap_or("identity") {
        "identity" if body.starts_with(&[0x1f,0x8b])=>"gzip",
        v=>v,
    };
    let bytes=match coding {
        "identity"=>Cow::Borrowed(body),
        "gzip"|"x-gzip"|"deflate"=>{
            let source:Box<dyn Read+'_>=if coding=="deflate" {
                Box::new(flate2::read::ZlibDecoder::new(body))
            }else{
                Box::new(flate2::read::MultiGzDecoder::new(body))
            };
            let mut decoded=vec![];
            source.take((MAX+1) as u64).read_to_end(&mut decoded)
                .context("W1 压缩正文损坏或没有完整保存")?;
            ensure!(decoded.len()<=MAX,"W1 解码后的正文超过 1 MiB");
            Cow::Owned(decoded)
        }
        _=>anyhow::bail!("W1 正文 Content-Encoding 未支持"),
    };
    let text=match bytes {
        Cow::Borrowed(raw)=>Cow::Borrowed(std::str::from_utf8(raw).context("W1 正文不是 UTF-8")?),
        Cow::Owned(raw)=>Cow::Owned(String::from_utf8(raw).context("W1 解码正文不是 UTF-8")?),
    };
    ensure!(!text.chars().any(|c|c.is_control()&&!matches!(c,'\n'|'\r'|'\t'|'\u{000c}')),
        "W1 原件包含二进制控制字符");
    Ok(text)
}
fn capture(a: Address<'_>) -> io::Result<Capture> {
    let started = Instant::now();
    let mode = if a.fixture {
        WINHTTP_ACCESS_TYPE_NO_PROXY
    } else {
        WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY
    };
    let user_agent = utf16("Yangmao-Ops public archive reader");
    let host = utf16(a.host);
    let method = utf16("GET");
    let path = utf16(a.uri);
    // Handles are owned for the duration of one bounded, non-redirecting GET.
    unsafe {
        let session = Handle::checked(WinHttpOpen(user_agent.as_ptr(), mode, null(), null(), 0))?;
        ok(WinHttpSetTimeouts(session.0, 4000, 6000, 6000, 8000))?;
        let connect = Handle::checked(WinHttpConnect(session.0, host.as_ptr(), a.port, 0))?;
        let request = Handle::checked(WinHttpOpenRequest(
            connect.0,
            method.as_ptr(),
            path.as_ptr(),
            null(),
            null(),
            null(),
            if a.fixture { 0 } else { WINHTTP_FLAG_SECURE },
        ))?;
        let flags =
            WINHTTP_DISABLE_COOKIES | WINHTTP_DISABLE_AUTHENTICATION | WINHTTP_DISABLE_REDIRECTS;
        ok(WinHttpSetOption(
            request.0,
            WINHTTP_OPTION_DISABLE_FEATURE,
            (&flags as *const u32).cast(),
            4,
        ))?;
        ok(WinHttpSendRequest(request.0, null(), 0, null(), 0, 0, 0))?;
        ok(WinHttpReceiveResponse(request.0, null_mut()))?;
        let mut status = 0u32;
        let mut length = 4;
        ok(WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            null(),
            (&mut status as *mut u32).cast(),
            &mut length,
            null_mut(),
        ))?;
        if status != 200 {
            return Ok(Capture {
                status,
                body: vec![],
                truncated: false,
                encoding: None,
            });
        }
        let encoding=content_encoding(&request);
        let mut body = Vec::new();
        let mut data = [0u8; 8192];
        loop {
            if started.elapsed() > Duration::from_secs(30) {
                return Ok(Capture {
                    status,
                    body,
                    truncated: true,
                    encoding,
                });
            }
            let mut count = 0;
            ok(WinHttpReadData(
                request.0,
                data.as_mut_ptr().cast(),
                data.len() as u32,
                &mut count,
            ))?;
            if count == 0 {
                break;
            }
            let remain = MAX - body.len();
            if count as usize > remain {
                body.extend_from_slice(&data[..remain]);
                return Ok(Capture {
                    status,
                    body,
                    truncated: true,
                    encoding,
                });
            }
            body.extend_from_slice(&data[..count as usize]);
        }
        Ok(Capture {
            status,
            body,
            truncated: false,
            encoding,
        })
    }
}
fn isolation(db: &Path, fixture: bool) -> Result<Connection> {
    let root = Path::new(".").join("state");
    fs::create_dir_all(&root)?;
    let parent = db.parent().context("请给出 state 下的独立读取库路径")?;
    let parent = parent.canonicalize()?;
    ensure!(
        parent.starts_with(root.canonicalize()?) && (!fixture || parent != root.canonicalize()?),
        "读取库必须在工作台私有 state 下；夹具须单独目录"
    );
    ensure!(
        db.file_name().is_some_and(|name| name == "public.sqlite3"),
        "只允许使用独立 public.sqlite3 读取库"
    );
    if db.exists() {
        ensure!(
            db.canonicalize()?.parent() == Some(parent.as_path()),
            "读取库必须位于指定位置"
        );
    }
    let c = Connection::open(db)?;
    c.busy_timeout(Duration::from_secs(5))?;
    c.execute_batch("PRAGMA journal_mode=WAL;
        CREATE TABLE IF NOT EXISTS capture_plan(id INTEGER PRIMARY KEY CHECK(id=1),hash TEXT NOT NULL,mode TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS captures(id TEXT PRIMARY KEY,url TEXT NOT NULL,state TEXT NOT NULL,http INTEGER,
          note TEXT,started TEXT NOT NULL,finished TEXT,raw BLOB);
        CREATE TABLE IF NOT EXISTS protected_origin(host TEXT PRIMARY KEY,source TEXT NOT NULL,reason TEXT NOT NULL,at TEXT NOT NULL);")?;
    Ok(c)
}
fn decode_plan(raw: &[u8], fixture: bool) -> Result<Plan> {
    let plan: Plan =
        serde_json::from_str(std::str::from_utf8(raw)?.trim_start_matches('\u{feff}'))?;
    NaiveDate::parse_from_str(&plan.date, "%Y-%m-%d")?;
    let mut ids = BTreeSet::new();
    let mut urls = BTreeSet::new();
    ensure!(
        !plan.sources.is_empty() && plan.sources.len() <= 250,
        "无有效来源或超过 250 个来源"
    );
    for s in &plan.sources {
        address(&s.url, fixture)?;
        ensure!(
            ids.insert(&s.id)
                && urls.insert(&s.url)
                && s.id.len() <= 160
                && !s.id.trim().is_empty()
                && !s.markers.is_empty()
                && s.markers.len() <= 10
                && s.markers
                    .iter()
                    .all(|m| !m.trim().is_empty() && m.len() <= 500),
            "来源 ID、网址或内容证据无效/重复"
        );
    }
    Ok(plan)
}

pub(crate) fn identity(raw: &[u8], fixture: bool, day: &str) -> Result<(String, usize)> {
    let plan = decode_plan(raw, fixture)?;
    ensure!(plan.date == day, "公开来源计划与晨班业务日不匹配");
    Ok((format!("{:x}", Sha256::digest(raw)), plan.sources.len()))
}

pub(crate) fn official_origin(url:&str,fixture:bool)->Result<String>{
    let addr=address(url,fixture)?;
    let domain=addr.host.trim_end_matches('.').to_ascii_lowercase();
    ensure!(!["x.com","twitter.com","t.co"].iter().any(|site|domain==*site||domain.ends_with(&format!(".{site}"))),
        "W1 不接管 X 站点");
    Ok(addr.origin())
}

pub(crate) fn official_one(url:&str,markers:&[String],fixture:bool)->Result<(Value,Option<Vec<u8>>,bool)>{
    official_one_with_body(url,markers,fixture,false)
}

pub(crate) fn official_w1_one(url:&str,markers:&[String],fixture:bool)->Result<(Value,Option<Vec<u8>>,bool)>{
    official_one_with_body(url,markers,fixture,true)
}

fn official_one_with_body(url:&str,markers:&[String],fixture:bool,w1:bool)->Result<(Value,Option<Vec<u8>>,bool)>{
    official_origin(url,fixture)?;
    ensure!(!markers.is_empty() && markers.len()<=10 && markers.iter().all(|m|!m.trim().is_empty()&&m.len()<=500),"缺官方页内容标记");
    let start=Utc::now().to_rfc3339();
    let mut encoding=None;
    let (state,http,reason,body,stop)=match capture(address(url,fixture)?) {
        Ok(c)=>{
            if w1 {encoding=c.encoding.clone();}
            classify_body(c,markers,w1)
        }
        Err(e)=>("transport_failed",None,Some(e.to_string()),None,false),
    };
    let disposition=match state {"captured"=>"read","http_not_read"=>"not_read",state=>state};
    let mut result=json!({"outcome":disposition,"reader_state":state,"http_status":http,"reason":reason,
        "started_at":start,"observed_at":Utc::now().to_rfc3339(),"request_sent":if state=="transport_failed"{None}else{Some(true)}});
    if let Some(coding)=encoding {result["content_encoding"]=coding.into();}
    Ok((result,body,stop))
}

pub(crate) fn run(args: &[String]) -> Result<Value> {
    run_with(args, |_| Ok(()))
}

#[derive(serde::Serialize)]
pub struct Material {
    pub id: String,
    pub url: String,
    pub received_at: String,
    pub digest: String,
    pub bytes: usize,
}
fn publish(
    c: &Connection,
    source: Option<&str>,
    callback: &mut impl FnMut(Material) -> Result<()>,
) -> Result<()> {
    let mut q=c.prepare("SELECT id,url,finished,raw FROM captures WHERE state='captured' AND (?1 IS NULL OR id=?1) ORDER BY rowid")?;
    let rows = q.query_map([source], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, Vec<u8>>(3)?,
        ))
    })?;
    for row in rows {
        let (id, url, received_at, raw) = row?;
        let digest = format!("{:x}", Sha256::digest(&raw));
        callback(Material {
            id,
            url,
            received_at,
            digest,
            bytes: raw.len(),
        })?;
    }
    Ok(())
}
pub(crate) fn raw_material(db: &Path, id: &str) -> Result<Option<Vec<u8>>> {
    let c = Connection::open_with_flags(db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    Ok(c.query_row(
        "SELECT raw FROM captures WHERE id=?1 AND state='captured'",
        [id],
        |r| r.get(0),
    )
    .optional()?)
}

pub(crate) fn loopback_targets(port: u16) -> Result<Value> {
    let reply = capture(Address {host:"127.0.0.1",port,uri:"/json/list",fixture:true})?;
    ensure!(reply.status == 200 && !reply.truncated, "原 Edge 未返回可核对的标签清单");
    Ok(serde_json::from_slice(&reply.body)?)
}
pub(crate) fn loopback_browser_version(port: u16) -> Result<Value> {
    let reply = capture(Address {host:"127.0.0.1",port,uri:"/json/version",fixture:true})?;
    ensure!(reply.status == 200 && !reply.truncated, "Edge 未返回浏览器标识");
    Ok(serde_json::from_slice(&reply.body)?)
}
pub(crate) fn run_with(
    args: &[String],
    mut callback: impl FnMut(Material) -> Result<()>,
) -> Result<Value> {
    let plan_path = Path::new(crate::opt(args, "--plan").context("需要 --plan")?);
    let db = Path::new(crate::opt(args, "--db").context("需要 --db")?);
    let fixture = args.iter().any(|x| x == "--fixture");
    let inspect = args.get(1).is_some_and(|a| a == "status");
    let raw = fs::read(plan_path)?;
    let plan_hash = format!("{:x}", Sha256::digest(&raw));
    let plan = decode_plan(&raw, fixture)?;
    let day = NaiveDate::parse_from_str(&plan.date, "%Y-%m-%d")?;
    let realm = if fixture { "fixture" } else { "public" };
    if !fixture && !inspect {
        let grant = fs::read_to_string(
            crate::opt(args, "--grant").context("正常公网读取须由统筹交接并给出本日授权")?,
        )?;
        let grant: Value = serde_json::from_str(grant.trim_start_matches('\u{feff}'))?;
        let now = Utc::now().with_timezone(&FixedOffset::east_opt(28800).unwrap());
        ensure!(
            now.date_naive() == day
                && grant["date"] == plan.date
                && grant["plan_sha256"] == plan_hash
                && grant["scope"] == "native-public-static-slice"
                && grant["sole_operator"] == true
                && grant["approved_by"]
                    .as_str()
                    .is_some_and(|s| !s.trim().is_empty()),
            "授权未绑定当日原计划和唯一运行方"
        );
    }
    let mut c = isolation(db, fixture)?;
    if !inspect {
        let guard_path = db.with_file_name("public.active.sqlite3");
        let mut guard = Connection::open(guard_path)?;
        guard.busy_timeout(Duration::ZERO)?;
        let _serial = guard
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .context("本批原生读取仍在运行")?;
        c.execute(
            "INSERT OR IGNORE INTO capture_plan VALUES (1,?1,?2)",
            params![plan_hash, realm],
        )?;
        verify_identity(&c, &plan_hash, realm)?;
        publish(&c, None, &mut callback)?;
        let in_flight = {
            let mut q = c.prepare("SELECT id,url FROM captures WHERE state='in_flight'")?;
            let rows = q.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        };
        if !in_flight.is_empty() {
            let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
            for (id, url) in in_flight {
                let origin = address(&url, fixture)?.origin();
                let note = "原进程未保存结果；保留停点，等待核实后再处理该来源";
                let now = Utc::now().to_rfc3339();
                tx.execute(
                    "UPDATE captures SET state='interrupted',note=?2,finished=?3 WHERE id=?1",
                    params![id, note, now],
                )?;
                tx.execute(
                    "INSERT OR IGNORE INTO protected_origin VALUES (?1,?2,?3,?4)",
                    params![origin, id, note, now],
                )?;
            }
            tx.commit()?;
        }
        let limit = crate::opt(args, "--limit")
            .map(str::parse::<usize>)
            .transpose()?
            .unwrap_or(plan.sources.len());
        ensure!(limit > 0, "本次读取上限至少为一条");
        let delay = if fixture {
            Duration::from_millis(180)
        } else {
            Duration::from_secs(8)
        };
        let mut attempted = 0;
        for source in &plan.sources {
            let addr = address(&source.url, fixture)?;
            let host = addr.origin();
            let present: bool = c.query_row(
                "SELECT EXISTS(SELECT 1 FROM captures WHERE id=?1)",
                [&source.id],
                |r| r.get(0),
            )?;
            if present {
                continue;
            }
            let stopped: Option<String> = c
                .query_row(
                    "SELECT reason FROM protected_origin WHERE host=?1",
                    [&host],
                    |r| r.get(0),
                )
                .optional()?;
            if let Some(reason) = stopped {
                c.execute("INSERT INTO captures(id,url,state,note,started,finished) VALUES (?1,?2,'protected_stop',?3,?4,?4)",
                    params![source.id,source.url,reason,Utc::now().to_rfc3339()])?;
                continue;
            }
            if attempted >= limit {
                break;
            }
            if let Some(last)=c.query_row("SELECT max(started) FROM captures WHERE http IS NOT NULL OR state IN ('in_flight','interrupted','transport_failed')",
                [],|r|r.get::<_,Option<String>>(0))?.and_then(|s|DateTime::parse_from_rfc3339(&s).ok()) {
                let elapsed=(Utc::now()-last.with_timezone(&Utc)).to_std().unwrap_or_default();
                if elapsed<delay {thread::sleep(delay-elapsed);}
            }
            let at = Utc::now().to_rfc3339();
            c.execute(
                "INSERT INTO captures(id,url,state,started) VALUES (?1,?2,'in_flight',?3)",
                params![source.id, source.url, at],
            )?;
            let (state, code, note, raw, stop) = match capture(addr) {
                Ok(result) => classify(result, &source.markers),
                Err(e) => ("transport_failed", None, Some(e.to_string()), None, false),
            };
            let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let at = Utc::now().to_rfc3339();
            tx.execute(
                "UPDATE captures SET state=?2,http=?3,note=?4,finished=?5,raw=?6 WHERE id=?1",
                params![source.id, state, code, note, at, raw],
            )?;
            if stop {
                tx.execute(
                    "INSERT OR IGNORE INTO protected_origin VALUES (?1,?2,?3,?4)",
                    params![host, source.id, note, at],
                )?;
            }
            tx.commit()?;
            attempted += 1;
            if state == "captured" {
                publish(&c, Some(&source.id), &mut callback)?;
            }
        }
    } else {
        verify_identity(&c, &plan_hash, realm)?;
    }
    let mut q = c.prepare(
        "SELECT id,url,state,http,note,started,finished,length(raw) FROM captures ORDER BY rowid",
    )?;
    let rows=q.query_map([],|r|Ok(json!({"id":r.get::<_,String>(0)?,"url":r.get::<_,String>(1)?,"state":r.get::<_,String>(2)?,
        "http":r.get::<_,Option<u32>>(3)?,"reason":r.get::<_,Option<String>>(4)?,"started":r.get::<_,String>(5)?,
        "finished":r.get::<_,Option<String>>(6)?,"saved_bytes":r.get::<_,Option<usize>>(7)?})))?.collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(
        json!({"mode":realm,"date":plan.date,"plan_sha256":plan_hash,"planned":plan.sources.len(),"records":rows,"database":db,
        "scope":"静态原件读取，仅证明已读到标记内容，不代表 W1 已完整或替代原晨采"}),
    )
}
fn verify_identity(c: &Connection, hash: &str, mode: &str) -> Result<()> {
    let current = c.query_row("SELECT hash,mode FROM capture_plan WHERE id=1", [], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
    })?;
    ensure!(
        current.0 == hash && current.1 == mode,
        "读取库绑定另一份计划；不能混用原有进度"
    );
    Ok(())
}
type Outcome = (
    &'static str,
    Option<u32>,
    Option<String>,
    Option<Vec<u8>>,
    bool,
);
fn classify(value: Capture, markers: &[String]) -> Outcome {
    classify_body(value,markers,false)
}

fn classify_body(value: Capture, markers: &[String], w1: bool) -> Outcome {
    let status = Some(value.status);
    if matches!(value.status, 401 | 403 | 407 | 429) {
        return (
            "denied",
            status,
            Some(format!("HTTP {}，已停止同域后续读取", value.status)),
            None,
            true,
        );
    }
    if value.status != 200 {
        return (
            "http_not_read",
            status,
            Some("未重试或跟随跳转".into()),
            None,
            false,
        );
    }
    let t = if w1 {
        match w1_text(&value.body,value.encoding.as_deref()) {
            Ok(text)=>text,
            Err(error)=>return ("partial",status,Some(format!("{error:#}")),Some(value.body),false),
        }
    } else { String::from_utf8_lossy(&value.body) };
    let lower = t.to_ascii_lowercase();
    if [
        "cf-chl-",
        "verify you are human",
        "just a moment...</title>",
        "/captcha/challenge",
        "<title>sign in",
        "<title>log in",
    ]
    .iter()
    .any(|marker| lower.contains(marker))
    {
        return (
            "challenge",
            status,
            Some("正文像登录或验证页面，已停止同域后续读取".into()),
            Some(value.body),
            true,
        );
    }
    if value.truncated || !markers.iter().all(|m| t.contains(m)) {
        return (
            "partial",
            status,
            Some("标记缺失或原件超过 1 MiB".into()),
            Some(value.body),
            false,
        );
    }
    ("captured", status, None, Some(value.body), false)
}
