use super::*;
use anyhow::ensure;
use serde::Serialize;

#[path = "backup_snapshot.rs"]
mod snapshot;

pub(super) const ID: &str = "backup";
const SCOPES: [(&str, &str, &str); 7] = [
    ("site_workspace", "站点与原项目文件", "directory"),
    ("material_files", "素材与素材库文件", "directory"),
    ("video_projects", "视频工程与配音", "directory"),
    ("material_sqlite", "素材库 SQLite", "database"),
    ("offers_sqlite", "权益库 SQLite", "database"),
    ("workbench_sqlite", "工作台运营库 SQLite", "database"),
    ("production_d1", "网站线上 D1", "database"),
];

#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct Policy {
    pub scopes: Vec<String>,
    pub retention_count: u32,
    pub minimum_free_gib: u32,
}

impl Default for Policy {
    fn default() -> Self {
        Self { scopes: SCOPES.iter().map(|s| s.0.into()).collect(),retention_count: 7,minimum_free_gib: 1 }
    }
}

impl Policy {
    fn validated(mut self) -> Result<Self> {
        ensure!(!self.scopes.is_empty() && self.scopes.iter().all(|id|SCOPES.iter().any(|s|s.0==id)),"备份范围只能选择登记的目录和数据库");
        let length=self.scopes.len();
        self.scopes.sort_by_key(|id|SCOPES.iter().position(|s|s.0==id));
        self.scopes.dedup();
        ensure!(self.scopes.len()==length,"备份范围不能重复");
        ensure!((2..=365).contains(&self.retention_count),"保留份数须为 2–365，保留本次及上一份成功快照");
        ensure!((1..=2048).contains(&self.minimum_free_gib),"可用空间告警须为 1–2048 GiB");
        Ok(self)
    }

    pub fn has(&self,id:&str) -> bool {self.scopes.iter().any(|s|s==id)}
    pub fn minimum(&self) -> u64 {u64::from(self.minimum_free_gib)*1024*1024*1024}
}

pub(super) fn policy(c:&Connection)->Result<Policy> {
    let raw:Option<String>=c.query_row("SELECT json_extract(body,'$.backup_policy') FROM task_config_events
      WHERE task=?1 AND json_type(body,'$.backup_policy')='object' ORDER BY version DESC LIMIT 1",[ID],|r|r.get(0)).optional()?;
    raw.map(|s|serde_json::from_str::<Policy>(&s)?.validated()).transpose().map(|v|v.unwrap_or_default())
}

#[derive(Deserialize,Serialize)]
struct Ownership {owner:String,effective_day:NaiveDate,actor:String,reason:String}

fn validate_ownership(o:&Ownership)->Result<()> {
    ensure!(matches!(o.owner.as_str(),"legacy"|"workbench") && !o.actor.trim().is_empty() && !o.reason.trim().is_empty(),"备份归属记录不完整");
    Ok(())
}

fn ownership(c:&Connection,day:Option<NaiveDate>)->Result<Option<Ownership>> {
    let raw:Option<String>=c.query_row("SELECT json_extract(body,'$.backup_ownership') FROM task_config_events
        WHERE task=?1 AND json_type(body,'$.backup_ownership')='object'
        AND (?2 IS NULL OR json_extract(body,'$.backup_ownership.effective_day')<=?2)
        ORDER BY json_extract(body,'$.backup_ownership.effective_day') DESC,version DESC LIMIT 1",
        params![ID,day.map(|d|d.to_string())],|r|r.get(0)).optional()?;
    raw.map(|s|{
        let v=serde_json::from_str(&s)?;
        validate_ownership(&v)?;
        Ok(v)
    }).transpose()
}

pub(super) fn owns(c:&Connection,day:NaiveDate)->Result<bool>{
    Ok(ownership(c,Some(day))?.is_some_and(|o|o.owner=="workbench"))
}

fn registered_site(app:&App)->Result<std::path::PathBuf> {
    let site=app.docs.parent().and_then(Path::parent).context("站点工作区未配置")?.canonicalize()?;
    let expected=Path::new(".").parent().context("缺少登记的项目根")?
        .join("yangmao-web").canonicalize()?;
    ensure!(site==expected,"备份只允许登记的站点工作区");
    Ok(site)
}

pub(super) fn describe(c:&Connection,app:&App,t:&Task,now:DateTime<Utc>)->Result<Value>{
    let day=now.with_timezone(&beijing()).date_naive();
    let owner=ownership(c,Some(day))?.map_or_else(||"legacy".into(),|o|o.owner);
    let pending=ownership(c,None)?.filter(|o|o.effective_day>day);
    let active=t.active(app)&&app.daily;
    let mut row=super::describe(c,t,active,now)?;
    let cfg=config(c,t)?;
    let policy=policy(c)?;
    let free=snapshot::available_bytes().ok();
    let configurable=app.daily && crate::daily_database(&app.db);
    let can_enable=active&&(owner=="workbench"||pending.as_ref().is_some_and(|o|o.owner=="workbench"));
    if owner=="legacy"{
        row["integration"]=READONLY.into();
        row["reason"]= "原备份班仍持执行权；工作台可预配，未接管当日班次".into();
        row["enabled"]=if can_enable {json!(cfg.enabled)}else{Value::Null};
    }
    if row["last_actual_run"]["result"]["receipt"].is_string() {
        if let Some(id)=row["last_actual_run"]["run_id"].as_str(){
            row["last_artifact"]=json!({"label":"查看工作台备份回执","date":row["last_actual_run"]["date"],
                "href":format!("/api/task-admin/runs/{id}"),"source":"工作台备份记录","execution_verified":true});
        }
    }
    row["controllable"]=can_enable.into();
    row["schedule"]["editable"]=configurable.into();
    row["backup"]=json!({"owner":owner,"pending_ownership":pending,"policy":policy,
        "default_policy":Policy::default(),"available_scopes":SCOPES.iter().map(|(id,label,kind)|json!({"id":id,"label":label,"kind":kind})).collect::<Vec<_>>(),
        "space":{"available_bytes":free,"minimum_free_bytes":policy.minimum(),"warning":free.map(|n|n<policy.minimum())},"configurable":configurable});
    Ok(row)
}

pub(super) fn apply(app:&App,t:&Task,action:Action)->ApiResult<Json<Value>> {
    if !app.daily||!crate::daily_database(&app.db) {
        return Err(invalid(StatusCode::FORBIDDEN,"备份配置只写入正式工作台"));
    }
    let mut c=connection(&app.db)?;
    let tx=c.transaction_with_behavior(TransactionBehavior::Immediate).map_err(anyhow::Error::from)?;
    let prev=config(&tx,t)?;
    let mut next=prev.clone();
    let prev_policy=policy(&tx)?;
    let mut settings=prev_policy.clone();
    let now=Utc::now();
    let today=now.with_timezone(&beijing()).date_naive();
    let mut transfer=None;
    let (expected,source)=match action{
        Action::SetEnabled{enabled,expected_version:Some(v),..}=>{
            if enabled&&(!t.active(app)||!(owns(&tx,today)?||ownership(&tx,None)?.is_some_and(|o|o.owner=="workbench"))){
                return Err(invalid(StatusCode::CONFLICT,"须先确认原备份班交还及工作台时钟可用"));
            }
            next.enabled=enabled;
            (v,"backup_enabled")
        }
        Action::SetSchedule{at,weekday:None,expected_version}=>{
            clock(&at).map_err(|e|invalid(StatusCode::BAD_REQUEST,&e.to_string()))?;
            next.at=at;
            (expected_version,"backup_schedule")
        }
        Action::SetBackupPolicy{scopes,retention_count,minimum_free_gib,expected_version}=>{
            settings=Policy{scopes,retention_count,minimum_free_gib}.validated().map_err(|e|invalid(StatusCode::BAD_REQUEST,&e.to_string()))?;
            (expected_version,"backup_policy")
        }
        Action::RestoreBackupDefaults{expected_version}=>{
            settings=Policy::default();
            next.at=t.time.to_owned();
            (expected_version,"backup_restore_defaults")
        }
        Action::SetBackupOwnership{owner,confirmed_handoff:true,actor,reason,effective_day,expected_version}=>{
            let date=NaiveDate::parse_from_str(&effective_day,"%Y-%m-%d").map_err(|_|invalid(StatusCode::BAD_REQUEST,"填写标准业务日期"))?;
            let o=Ownership {owner,effective_day:date,actor:actor.trim().into(),reason:reason.trim().into()};
            validate_ownership(&o).map_err(|e|invalid(StatusCode::BAD_REQUEST,&e.to_string()))?;
            if date.to_string()!=effective_day||date<=today||o.actor.chars().count()>80||o.reason.chars().count()>500||
                ownership(&tx,None)?.is_some_and(|previous|previous.effective_day>date){
                return Err(invalid(StatusCode::CONFLICT,"改归属须由原执行方交还后登记未来班，不得覆盖更晚的既定交接"));
            }
            if o.owner=="workbench" {
                if !t.active(app)||!settings.has("workbench_sqlite") {
                    return Err(invalid(StatusCode::CONFLICT,"接班须有工作台时钟并包含运营库"));
                }
                registered_site(app).and_then(|_|snapshot::with_idle_root()).map_err(|e|invalid(StatusCode::CONFLICT,&e.to_string()))?;
            }
            transfer=Some(o);
            (expected_version,"backup_ownership")
        }
        _=>return Err(invalid(StatusCode::BAD_REQUEST,"备份设置须带配置版本；交接须明确确认")),
    };
    if expected!=prev.version{return Err(invalid(StatusCode::CONFLICT,"备份配置已更新，请刷新后再改"));}
    if next.enabled&&!settings.has("workbench_sqlite"){
        return Err(invalid(StatusCode::CONFLICT,"启用的项目备份须包含工作台运营库"));
    }
    if next.enabled!=prev.enabled||next.at!=prev.at||settings!=prev_policy||transfer.is_some(){
        next.version+=1;
        next.effective=stamp(now);
        let mut detail=json!({"backup_policy":settings,"previous_backup_policy":prev_policy});
        if let Some(change)=transfer {detail["backup_ownership"]=json!(change);}
        set_with_detail(&tx,t,&prev,&next,&next.effective,source,detail)?;
    }
    tx.commit().map_err(anyhow::Error::from)?;
    Ok(Json(describe(&c,app,t,now)?))
}

fn run_result(c:&Connection,id:i64,status:&str,reason:&str,body:Value)->Result<()>{
    finish(c,id,&stamp(Utc::now()),status,reason,body)
}

pub(super) fn reconcile(c:&Connection,id:i64,day:&str,at:&str)->Result<()> {
    let result=snapshot::receipt_for(id,day);
    let (state,why,mut body)=match result {
        Ok(Some(v))=>(if v["status"]=="success"{"success"}else{"failed"},"existing_backup_receipt",v),
        Ok(None)=>("interrupted","clock_restarted",json!({"summary":"备份中断；没有已核终态原件，同班不重跑"})),
        Err(e)=>("interrupted","receipt_unavailable",json!({"summary":"备份中断；原回执暂不能核实，同班不重跑","reason":e.to_string()})),
    };
    body["replayed"]=false.into();
    event(c,id,at,"reconcile",json!({"replayed":false,"step":"read_existing_snapshot"}))?;
    finish(c,id,at,state,why,body)
}

pub(super) fn launch(app:&App,id:i64,day:String,policy:Policy)->Result<()> {
    let db=app.db.clone();
    let site=match registered_site(app) {
        Ok(site)=>site,
        Err(error)=>return run_result(&connection(&app.db)?,id,"failed","backup_preflight",json!({"step":"scope","summary":"备份源目录未通过登记核对","reason":format!("{error:#}")})),
    };
    if let Err(e)=std::thread::Builder::new().name("yangmao-backup-worker".into()).spawn(move||{
        let result=snapshot::run(&db,&site,id,&day,&policy,|phase,body|{
            let c=connection(&db)?;
            event(&c,id,&stamp(Utc::now()),phase,body)
        });
        let (status,reason,body)=match result {
            Ok(v) if v["status"]=="skipped"=>("skipped","prior_backup_or_busy",v),
            Ok(v) if v["status"]=="failed"=>("failed","backup_failed",v),
            Ok(v)=>("success","restore_verified",v),
            Err(e)=>("failed","backup_preflight",json!({"step":"preflight","summary":"备份启动或前置检查失败","reason":format!("{e:#}")})),
        };
        if let Err(e)=connection(&db).and_then(|c|run_result(&c,id,status,reason,body)){
            eprintln!("备份任务 {id} 回写失败；下次只读原回执：{e:#}");
        }
    }){
        let c=connection(&app.db)?;
        run_result(&c,id,"failed","worker_start_failed",json!({"summary":"未启动备份执行器","reason":e.to_string()}))?;
    }
    Ok(())
}
