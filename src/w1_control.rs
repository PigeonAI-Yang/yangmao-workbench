use anyhow::{ensure,Context,Result};
use chrono::{DateTime,FixedOffset,NaiveDate,Utc};
use rusqlite::{params,Connection,OptionalExtension};
use serde_json::{json,Value};
use sha2::{Digest,Sha256};

pub(crate) const TASK:&str="morning_w1";

pub(crate) fn due(day:&str)->Result<DateTime<FixedOffset>> {
    Ok(DateTime::parse_from_rfc3339(&format!("{day}T07:30:00+08:00"))?)
}

pub(crate) fn decision(c:&Connection,day:&str)->Result<Option<Value>> {
    let row=c.query_row("SELECT body FROM task_config_events WHERE task=?1
        AND json_extract(body,'$.w1.effective_day')<=?2
        ORDER BY json_extract(body,'$.w1.effective_day') DESC,version DESC LIMIT 1",
        params![TASK,day],|r|r.get::<_,String>(0)).optional()?;
    row.map(|raw|->Result<Value>{
        let doc:Value=serde_json::from_str(&raw)?;
        let mut decision=doc["w1"].clone();
        ensure!(matches!(decision["owner"].as_str(),Some("workbench"|"legacy")) &&
            decision["enabled"].is_boolean()&&decision["version"].as_i64().is_some_and(|v|v>0) &&
            decision["actor"].as_str().is_some_and(|s|!s.trim().is_empty()) &&
            decision["saved_at"].as_str().and_then(|at|DateTime::parse_from_rfc3339(at).ok())
                .zip(decision["effective_day"].as_str().and_then(|d|due(d).ok()))
                .is_some_and(|(saved,due)|saved<due&&saved<=Utc::now()),
            "W1 持续归属记录不完整");
        decision["sha256"]=format!("{:x}",Sha256::digest(raw.as_bytes())).into();
        Ok(decision)
    }).transpose()
}

pub(crate) fn latest(c:&Connection)->Result<Option<Value>> {
    let raw=c.query_row("SELECT body FROM task_config_events WHERE task=?1 ORDER BY version DESC LIMIT 1",
        [TASK],|r|r.get::<_,String>(0)).optional()?;
    raw.map(|s|->Result<Value>{let doc:Value=serde_json::from_str(&s)?;Ok(doc["w1"].clone())}).transpose()
}

pub(crate) enum Change { Switch(bool), Transfer {owner:String,confirmed:bool} }

pub(crate) fn save(c:&Connection,raw_day:&str,actor:&str,reason:&str,expect:i64,change:Change,can_run:bool)->Result<()> {
    let day=NaiveDate::parse_from_str(raw_day,"%Y-%m-%d")?;
    ensure!(day.to_string()==raw_day,"填写标准业务日期 YYYY-MM-DD");
    let now=Utc::now();
    let planned=due(raw_day)?;
    ensure!(planned>now,"只能从尚未开始的 07:30 班生效；本班和历史留在原账");
    ensure!(!actor.trim().is_empty()&&actor.chars().count()<=80&&!reason.trim().is_empty()&&reason.chars().count()<=500,
        "请填写责任人和变更原因");
    let old=latest(c)?;
    let old_version=old.as_ref().and_then(|v|v["version"].as_i64()).unwrap_or(0);
    ensure!(old_version==expect,"归属配置已更新，请刷新后重填");
    let previously_scheduled=old.as_ref().and_then(|v|v["effective_day"].as_str()).unwrap_or("");
    ensure!(raw_day>=previously_scheduled,"已有更晚的生效安排；可在该生效日修订，不能在其前插入一条会被覆盖的安排");
    let previous_owner=old.as_ref().and_then(|v|v["owner"].as_str()).unwrap_or("legacy");
    let (owner,enabled,source,confirmed)=match change {
        Change::Switch(value)=>{
            ensure!(previous_owner=="workbench","W1 仍归原采集；先完成长期归属，不可用开关代替交接");
            ("workbench",value,"set_enabled",false)
        }
        Change::Transfer{owner,confirmed}=>{
            ensure!(confirmed,"交接或交还前须确认唯一执行者，且旧边或新边无未决请求要在本班接手");
            match owner.as_str() {
                "workbench"=>("workbench",true,"transfer_to_workbench",true),
                "legacy"=>("legacy",false,"return_to_legacy",true),
                _=>anyhow::bail!("执行者必须为 workbench 或 legacy"),
            }
        },
    };
    ensure!(!enabled||can_run,"此实例未启 W1 执行器，不可登记为自动运行");
    let handled:bool=c.query_row("SELECT EXISTS(SELECT 1 FROM w1_release_head WHERE day=?1
        UNION ALL SELECT 1 FROM w1_automatic_runs WHERE day=?1
        UNION ALL SELECT 1 FROM w1_groups WHERE day=?1 AND (state<>'legacy_owned' OR started_at IS NOT NULL))",
        [raw_day],|r|r.get(0))?;
    ensure!(!handled,"拟生效班次已有领取、交接或未决；不得换人再跑");
    let version=old_version.checked_add(1).context("W1 配置版本超出可用范围")?;
    let saved=now.with_timezone(planned.offset()).to_rfc3339();
    let next=json!({"owner":owner,"enabled":enabled,"version":version,"effective_day":raw_day,
        "actor":actor.trim(),"reason":reason.trim(),"saved_at":saved,"confirmed_handoff":confirmed});
    let current=json!({"enabled":enabled,"at":"07:30","weekday":null,"version":version,"effective_at":planned.to_rfc3339()});
    let previous=old.as_ref().map_or_else(||json!({"enabled":false,"at":"07:30","weekday":null,"version":0,"effective_at":""}),|v|
        json!({"enabled":v["enabled"],"at":"07:30","weekday":null,"version":v["version"],
            "effective_at":v["effective_day"].as_str().and_then(|d|due(d).ok()).map(|d|d.to_rfc3339())}));
    c.execute("INSERT INTO task_configs VALUES(?1,?2,'07:30',NULL,?3,?4)
        ON CONFLICT(task) DO UPDATE SET enabled=excluded.enabled,version=excluded.version,effective_at=excluded.effective_at",
        params![TASK,enabled,version,planned.to_rfc3339()])?;
    c.execute("INSERT INTO task_config_events VALUES(?1,?2,?3,?4)",params![TASK,version,saved,
        json!({"source":source,"owner":"采集","timezone":"Asia/Shanghai","w1":next,"previous_w1":old,
            "previous":previous,"current":current}).to_string()])?;
    Ok(())
}
