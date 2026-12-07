import React from "react";
import {ShortQueuePanel} from "../ui/short-queue-panel";
import type {FrameProps} from "../ui/main";

/*
 * X 短帖队列全页视图（2026-12-06 站主指令：不做弹层，做成全页表格）。
 * 与「派单与交接」顶栏的短帖队列入口同一份 ShortQueuePanel：四层状态核对、
 * 响亮告警置顶、行级分页。数据每 30 秒按真实后台状态刷新，不从目标时间猜测。
 */
export function Queue({date,day}:Pick<FrameProps,"date"|"day">){
  return <div className="view" data-view="queue"><div className="bar"><h1 className="view-title">短帖队列</h1></div>
    <ShortQueuePanel key={`sq:${date}`} date={date}
      drafts={(day?.drafts||[]).filter(d=>d.channel==="x"&&d.revision>0).map(d=>({fact:d.fact,title:d.title,revision:d.revision}))}/>
  </div>;
}