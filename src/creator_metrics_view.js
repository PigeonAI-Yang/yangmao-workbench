({platform, account, workId, stage, origin, expected, fixture}) => {
  const out = (status, extra = {}) => JSON.stringify({status, ...extra});
  const visible = e => !!e && e.getClientRects().length > 0 && getComputedStyle(e).visibility === "visible";
  const all = (root, selector) => [...root.querySelectorAll(selector)].filter(visible);
  const text = e => (e?.innerText || e?.textContent || "").trim();
  const route = a => {
    try {
      const u = new URL(a.href,location.href);
      return u.origin === origin ? u.pathname + u.search : null;
    } catch { return null; }
  };
  const auth = /^(?:Sign in|Log in|登录|请登录|扫码登录)$/i;
  const pageTitle = all(document,"h1,h2,[role=heading]").slice(0,10).map(text);
  if (pageTitle.some(t=>/^(?:Verify (?:it.s you|your identity)|Security check|安全验证|请完成验证)$/i.test(t))) {
    return out("verification_required");
  }
  if (pageTitle.some(t=>auth.test(t)) || all(document,'input[type=password]').length) {
    return out("login_required");
  }
  if (location.href !== expected) return out("route_unconfirmed");
  if (document.readyState !== "complete") return out("loading");

  const labels = platform === "youtube" ? {
    "views":"video_views","观看次数":"video_views","观看量":"video_views","播放量":"video_views",
    "impressions":"thumbnail_impressions","展示次数":"thumbnail_impressions","缩略图展示次数":"thumbnail_impressions",
    "unique viewers":"unique_viewers","独立观众":"unique_viewers","唯一身份观众":"unique_viewers",
    "likes":"likes","comments":"comments","点赞次数":"likes","评论数":"comments",
  } : {
    "播放量":"video_views","播放次数":"video_views","观看人数":"unique_viewers",
    "点赞数":"likes","评论数":"comments",
  };
  const counts = root => {
    const matches=new Map(), ambiguous=new Set();
    const put=(label, raw)=>{
      const key=labels[label.toLowerCase()];
      if (!key || !raw) return;
      if (matches.has(key) && (matches.get(key).raw!==raw || matches.get(key).label!==label)) ambiguous.add(key);
      else matches.set(key,{metric:key,label,raw});
    };
    for (const el of all(root,"ytcp-analytics-key-metric-card,ytcp-analytics-key-metrics-card [role=tab],ytcp-analytics-key-metrics-card .key-metric,ytcp-analytics-key-metrics-card .metric,dl, tr,[data-metric-card]")) {
      if (el.tagName==="DL") {
        for (const dt of all(el,"dt")) if (dt.nextElementSibling?.tagName==="DD") put(text(dt),text(dt.nextElementSibling));
        continue;
      }
      if (el.tagName==="TR") {
        const cells=all(el,"th,td");
        if (cells.length===2 && cells[0].tagName==="TH") put(text(cells[0]),text(cells[1]));
        continue;
      }
      const name=all(el,'[data-label],#metric-label,#label,.metric-label,.metric-title,[role=heading]');
      const value=all(el,'[data-value],#metric-value,#value,.metric-value');
      if (name.length===1 && value.length===1) put(text(name[0]),text(value[0]));
    }
    return [...matches].filter(([key])=>!ambiguous.has(key)).map(([,metric])=>metric);
  };
  if (platform === "youtube") {
    const videoPrefix="/video/"+workId;
    const linkedVideo = a => route(a)?.match(/^\/video\/([A-Za-z0-9_-]{11})\//)?.[1] || null;
    const analytics = root => {
      const links=all(root,"a[href]").map(route).filter(path => path === videoPrefix+"/analytics"
        || /^\/video\/[A-Za-z0-9_-]{11}\/analytics\/(?:tab-overview|tab-reach|tab-audience)(?:\/period-default)?$/.test(path||"")
           && path.startsWith(videoPrefix+"/"));
      const unique=[...new Set(links)];
      return unique.length===1 ? unique[0] : unique.find(p=>p.endsWith("/tab-overview/period-default")||p.endsWith("/tab-overview")) || null;
    };
    const authorLinks=all(document,'ytcp-navigation-drawer a[href],ytcp-header a[href],nav[aria-label] a[href]')
      .map(route).map(p=>p?.match(/^\/channel\/(UC[A-Za-z0-9_-]{22})(?:\/|$)/)?.[1]).filter(Boolean);
    const authors=[...new Set(authorLinks)];
    if (authors.some(id=>id!==account)) return out("account_mismatch");
    if (stage==="list") {
      if (authors.length!==1) return out("account_identity_unconfirmed");
      const rows=all(document,"ytcp-video-row").filter(row=>all(row,'a[href]').some(a=>linkedVideo(a)===workId));
      if (rows.length>1) return out("work_identity_ambiguous");
      return out("list_verified",{account, work_id:workId, analytics:rows.length ? analytics(rows[0]) : null,
        listed:rows.length===1});
    }
    if (stage==="editor") {
      if (authors.length!==1) return out("account_identity_unconfirmed");
      const pane=all(document,"ytcp-video-metadata-editor,ytcp-video-details,ytcp-video-navigation,ytcp-video-page");
      if (!pane.length && !fixture) return out("work_identity_unconfirmed");
      const href=analytics(document);
      return href ? out("editor_verified",{analytics:href}) : out("analytics_entry_unconfirmed");
    }
    const back=all(document,"a[href]").filter(a=>route(a)===videoPrefix+"/edit");
    const main=all(document,"ytcp-video-analytics,ytcp-video-analytics-overview,ytcp-video-analytics-reach,ytcp-analytics,[role=main],main");
    if (!main.length || !back.length) return out("work_identity_unconfirmed");
    const periods=all(document,"ytcp-date-range-selector,ytcp-analytics-date-range-selector,[aria-haspopup=listbox],[data-period]")
      .map(text).filter(t=>/^(?:Since published|Since publication|自发布以来|自发布后|自发布日期以来|发布至今)(?:\s|$)/i.test(t));
    if (!periods.length) return out("metric_period_unconfirmed");
    const root=main.find(e=>e.matches("ytcp-video-analytics,ytcp-video-analytics-overview,ytcp-video-analytics-reach,ytcp-analytics")) || main[0];
    const metrics=counts(root);
    return out(metrics.length ? "observed" : "metrics_unconfirmed",
      {account,work_id:workId,period:"since_published",period_label:periods[0],surface:"video_analytics",metrics});
  }
  const root=document.querySelector("wujie-app")?.shadowRoot;
  if (!root) return out("backend_unconfirmed");
  if (all(root,"h1,h2,[role=heading]").map(text).some(t=>auth.test(t))) return out("login_required");
  const identities=all(root,"header [data-finder-account],nav [data-finder-account],header [data-finder-username]")
    .map(e=>e.dataset.finderAccount||e.dataset.finderUsername).filter(Boolean);
  const accounts=[...new Set(identities)];
  if (accounts.length!==1) return out("account_identity_unconfirmed");
  if (accounts[0]!==account) return out("account_mismatch");
  const rows=all(root,".post-feed-item").filter(row=>[row.dataset.postId,row.dataset.objectId].includes(workId));
  if (rows.length!==1) return out(rows.length ? "work_identity_ambiguous" : "work_identity_unconfirmed");
  const row=rows[0];
  const period=all(row,"[data-period], .stat-period, .data-period").map(text).find(t=>/^(?:累计|发布至今|自发布以来)$/.test(t));
  if (!period) return out("metric_period_unconfirmed");
  const metrics=counts(row);
  return out(metrics.length ? "observed" : "metrics_unconfirmed",
    {account,work_id:workId,period:"since_published",period_label:period,surface:"creator_post_list",metrics});
}
