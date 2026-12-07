use crate::{same_host,ApiResult,App};
use anyhow::{ensure,Result};
use axum::{extract::State,http::HeaderMap,Json};
use serde_json::{json,Value};
use std::{fs::{self,File,OpenOptions},io::{Read,Seek,SeekFrom},path::{Path,PathBuf},sync::Arc};

pub(crate) fn control(raw:Option<&str>,db:&Path)->Result<Option<PathBuf>> {
    let Some(raw)=raw else{return Ok(None);};
    let path=Path::new(raw);
    ensure!(crate::daily_database(db)&&path.is_absolute()&&path.is_dir(),
        "工作台宿主控制目录仅用于现有日常库，须是已存在的绝对目录");
    let expected=db.parent().unwrap().join("runtime/workbench/host").canonicalize()?;
    ensure!(path.canonicalize()?==expected,"宿主控制目录须在固定工作台运行目录");
    Ok(Some(expected))
}

pub(crate) fn hold_daily(db:&Path)->Result<File> {
    let file=OpenOptions::new().read(true).write(true).create(true).truncate(false)
        .open(db.canonicalize()?.with_extension("workbench-serving.lock"))?;
    file.try_lock()?;
    Ok(file)
}

pub(crate) async fn stopping(path:Option<PathBuf>,mut clock_done:tokio::sync::oneshot::Receiver<()>) {
    let pause=path.map(|p|p.join("paused"));
    loop {
        if pause.as_ref().is_some_and(|p|p.is_file()){return;}
        tokio::select! {
            _ = &mut clock_done => return,
            _ = tokio::time::sleep(std::time::Duration::from_secs(1)) => {}
        }
    }
}

fn read_events(path:&Path)->Result<Vec<Value>> {
    let mut file= match File::open(path.join("events.jsonl")) {
        Ok(file)=>file,
        Err(e) if e.kind()==std::io::ErrorKind::NotFound=>return Ok(vec![]),
        Err(e)=>return Err(e.into()),
    };
    let len=file.metadata()?.len();
    let start=len.saturating_sub(32*1024);
    file.seek(SeekFrom::Start(start))?;
    let mut bytes=vec![];
    file.take(len-start).read_to_end(&mut bytes)?;
    let lines=String::from_utf8_lossy(&bytes);
    let lines=if start>0 {lines.split_once('\n').map_or("",|(_,whole)|whole)}else{lines.as_ref()};
    let mut events=lines.lines().rev().filter_map(|line|{
        let r:Value=serde_json::from_str(line.trim_start_matches('\u{feff}')).ok()?;
        let kind=r["event"].as_str()?;
        Some(json!({"event":kind,"at":r["at"],"pid":r["pid"],"exit_code":r["exit_code"],
            "retry_in_seconds":r["retry_in_seconds"]}))
    }).take(12).collect::<Vec<_>>();
    events.reverse();
    Ok(events)
}

pub(crate) async fn read(State(app):State<Arc<App>>,headers:HeaderMap)->ApiResult<Json<Value>> {
    same_host(&app,&headers)?;
    let Some(path)=app.host_control.as_ref() else {
        return Ok(Json(json!({"managed":false,"state":"manual_instance","service_pid":std::process::id()})));
    };
    let paused=path.join("paused").is_file();
    let events=read_events(path)?;
    let child=fs::read_to_string(path.join("child.json")).ok()
        .and_then(|raw|serde_json::from_str::<Value>(&raw).ok());
    let pid=std::process::id();
    Ok(Json(json!({"managed":true,"state":if paused{"draining_for_maintenance"}else{"serving"},
        "service_pid":pid,"started_at":child.as_ref().filter(|v|v["pid"]==pid).and_then(|v|v["started"].as_str()),
        "recent_events":events})))
}
