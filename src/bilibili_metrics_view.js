(function (expected) {
  const visible = node => node instanceof HTMLElement &&
    node.getClientRects().length && !node.closest('[hidden],[aria-hidden="true"]') &&
    getComputedStyle(node).visibility === "visible";
  const found = (root, selector) => [...root.querySelectorAll(selector)].filter(visible);
  const result = (status, fields={}) => JSON.stringify({status,...fields});
  if(location.href!==expected.url || !expected.background && document.visibilityState!=="visible" ||
    document.readyState==="loading") return result("page_unconfirmed");
  const text=node=>(node.innerText||"").replace(/\s+/g," ").trim();
  const messages=found(document,'[role="alert"],[role="dialog"] h1,[role="dialog"] h2,main h1,main h2').map(text);
  if(messages.some(s=>/^(?:安全验证|访问验证|请完成验证|验证码|访问受限)[。！!]?$/.test(s)))
    return result("verification_required");
  if(found(document,'[role="dialog"] input[type="password"],[role="dialog"] [class*="qrcode" i]').length ||
    messages.some(s=>/^(?:扫码登录|请先登录|登录后查看)[。！!]?$/.test(s))) return result("login_required");
  const navigation=found(document,expected.fixture?"header":'header,[role="banner"],.bcc-header,.header')
    .filter(n=>!n.parentElement?.closest("header,[role='banner'],.bcc-header,.header"));
  const accountValue=value=>{
    if(value==null)return [];
    const raw=String(value).trim();
    if(!raw)return [];
    try {
      const url=new URL(raw,location.href);
      if(url.origin==="https://space.bilibili.com"&&!url.username&&!url.password){
        const m=url.pathname.match(/^\/([1-9]\d*)\/?$/);
        if(m)return [m[1]];
      }
    } catch {}
    return /^([1-9]\d{5,23})$/.test(raw)?[raw]:[];
  };
  const accountLink=link=>accountValue(link?.href);
  const accountAttributes=(roots, names)=>{
    const values=[];
    for(const root of roots){
      if(!root)continue;
      for(const node of [root,...root.querySelectorAll("*")]){
        for(const name of names){
          if(node.hasAttribute?.(name))values.push(...accountValue(node.getAttribute(name)));
        }
      }
    }
    return [...new Set(values)];
  };
  const runtimeAccounts=()=>{
    const states=[window.__INITIAL_STATE__,window.__APP_STATE__,window.__NUXT__,window.__NEXT_DATA__];
    const values=[];
    for(const state of states){
      for(const holder of [state?.userInfo,state?.user,state?.account,state?.loginInfo,state?.user_info]){
        if(holder&&typeof holder==="object")for(const key of ["mid","uid","userId","user_id","userID"]){
          if(holder[key]!=null)values.push(...accountValue(holder[key]));
        }
      }
    }
    return [...new Set(values)];
  };
  const headerAccounts=new Set(navigation.flatMap(root=>found(root,'a[href]').flatMap(accountLink)));
  const names=/^(?:账号菜单|帐号菜单|账户菜单|用户菜单|个人中心|我的账号|我的账户|个人资料)$/;
  const named=node=>(node.getAttribute("aria-label")||node.getAttribute("title")||text(node)).trim();
  const buttons=[...new Set(navigation.flatMap(root=>found(root,'button,[role="button"]'))
    .filter(node=>!node.closest('a[href],[inert],[aria-disabled="true"]')&&!node.disabled&&names.test(named(node))))];
  const trigger=buttons.length===1?buttons[0]:null;
  const controls=trigger?.getAttribute("aria-controls");
  const identified=controls&&document.getElementById(controls);
  const bound=identified&&visible(identified)&&trigger.getAttribute("aria-expanded")==="true"?identified:null;
  const logout=el=>/^(?:退出登录|登出|注销登录)$/.test(named(el));
  const dialogs=found(document,'[role="dialog"]').length;
  const selfMenus=[...new Set(found(document,'[role="menu"],[role="dialog"],[role="listbox"]').filter(node=>
    found(node,'button,a,[role="button"],[role="menuitem"]').some(logout)))];
  const accountMenu=bound||(selfMenus.length===1?selfMenus[0]:null);
  const ownLinks=accountMenu?found(accountMenu,'a[href]').filter(link=>
    /^(?:我的主页|我的空间|个人主页|个人空间|我的个人空间|进入个人空间|访问个人空间)$/.test(named(link))):[];
  const menuAccounts=new Set(ownLinks.flatMap(accountLink));
  const avatars=[...new Set(navigation.flatMap(root=>found(root,'a.avatar.el-popover__reference'))
    .filter(anchor=>anchor.querySelector("img")&&anchor.parentElement?.classList.contains("el-popover__reference-wrapper")))];
  const avatar=avatars.length===1?avatars[0]:null;
  const direct=avatar?accountLink(avatar):[];
  const described=avatar?.getAttribute("aria-describedby")?.trim().split(/\s+/)||[];
  const linked=described.length===1?document.getElementById(described[0]):null;
  const inline=avatar?[...avatar.parentElement.parentElement.children].filter(el=>el.matches('.el-popover[role="tooltip"]')):[];
  const panels=[...new Set([linked,...inline].filter(el=>el?.matches('.el-popover[role="tooltip"]')))];
  const avatarPanel=panels.length===1?panels[0]:null;
  const avatarMenu=avatarPanel&&visible(avatarPanel)?found(avatarPanel,'a[href]').filter(link=>
    /^(?:我的主页|我的空间|个人主页|个人空间|我的个人空间|进入个人空间|访问个人空间)$/.test(named(link))).flatMap(accountLink):[];
  const identityAttrs=["data-mid","data-uid","data-user-id","data-userid","data-creator-id","data-creator-uid","mid","uid"];
  const avatarAttributeAccounts=accountAttributes(avatar?[avatar,avatar.parentElement,avatar.parentElement?.parentElement]:[],identityAttrs);
  const avatarPanelAttributeAccounts=accountAttributes(avatarPanel?[avatarPanel]:[],identityAttrs);
  const avatarPanelSpaceAccounts=avatarPanel&&visible(avatarPanel)?accountAttributes([avatarPanel],
    ["href","data-href","data-url","data-link","data-path","to"]):[];
  const runtimeUidAccounts=runtimeAccounts();
  const avatarAccounts=[...new Set([...direct,...avatarMenu,...avatarPanelSpaceAccounts,
    ...avatarAttributeAccounts,...avatarPanelAttributeAccounts,...runtimeUidAccounts])];
  const accounts=avatars.length?new Set(avatarAccounts):menuAccounts.size?menuAccounts:
    runtimeUidAccounts.length?new Set(runtimeUidAccounts):headerAccounts;
  const identitySource=direct.length?"creator_avatar_space_link":avatarMenu.length?"creator_avatar_popover_space_link":
    avatarPanelSpaceAccounts.length?"creator_avatar_popover_space_value":
    avatarAttributeAccounts.length?"creator_avatar_uid_attribute":
    avatarPanelAttributeAccounts.length?"creator_avatar_panel_uid_attribute":
    runtimeUidAccounts.length?"creator_runtime_uid":"current_account_menu_space_link";
  const safeTokens=/^(?:[_-]?(?:bili|bcc)[_-])?[a-z_-]*(?:avatar|account|profile|user|login|popover|dropdown|header)[a-z_-]*$/i;
  const cues=[...new Set(navigation.flatMap(root=>found(root,'img,button,[role="button"],[aria-haspopup],[tabindex],div,span'))
    .filter(node=>node.matches("img,button,[role='button'],[aria-haspopup],[tabindex]")||
      [...node.classList].some(token=>safeTokens.test(token))))].slice(0,20).map(node=>({
      tag:node.localName,
      type:["button","menuitem","img","link"].includes(node.getAttribute("role"))?node.getAttribute("role"):null,
      classes:[...node.classList].filter(x=>x.length<=36&&safeTokens.test(x)).slice(0,3),
      has_label:node.hasAttribute("aria-label")||node.hasAttribute("title"),
      popup:node.hasAttribute("aria-haspopup"),controls:node.hasAttribute("aria-controls"),
      link:!!node.closest("a[href]")
    }));
  const diagnostic={header_regions:navigation.length,header_uid_candidates:headerAccounts.size,
    named_menu_controls:buttons.length,verified_menu_visible:!!accountMenu,
    self_space_links:ownLinks.length,menu_uid_candidates:menuAccounts.size,
    visible_modal_count:dialogs,header_control_shapes:cues,creator_avatar_controls:avatars.length,
    avatar_space_candidates:direct.length,avatar_bound_popovers:panels.length,avatar_popover_self_links:avatarMenu.length,
    avatar_popover_space_value_candidates:avatarPanelSpaceAccounts.length,
    avatar_attribute_uid_candidates:avatarAttributeAccounts.length,
    avatar_panel_uid_candidates:avatarPanelAttributeAccounts.length,
    runtime_uid_candidates:runtimeUidAccounts.length};
  const canHover=!!avatar&&!direct.length&&!!avatarPanel&&!visible(avatarPanel)&&!dialogs;
  if(expected.action==="avatar_hover_once"){
    if(!canHover)return result("account_unconfirmed",{diagnostic,menu_action:"not_dispatched"});
    avatar.dispatchEvent(new MouseEvent("mouseenter"));
    return result("account_unconfirmed",{diagnostic,menu_action:"dispatched"});
  }
  const canOpen=!avatars.length&&headerAccounts.size===0&&menuAccounts.size===0&&!accountMenu&&
    !!trigger&&!dialogs&&trigger.getAttribute("aria-expanded")!=="true"&&
    (trigger.hasAttribute("aria-controls")||["true","menu","dialog"].includes(trigger.getAttribute("aria-haspopup")));
  if(expected.action==="account_menu_once"){
    if(!canOpen)return result("account_unconfirmed",{diagnostic,menu_action:"not_dispatched"});
    trigger.click();
    return result("account_unconfirmed",{diagnostic,menu_action:"dispatched"});
  }
  if(accounts.size!==1) return result("account_unconfirmed",{diagnostic,may_open_menu:canOpen,may_hover_avatar:canHover});
  if(!accounts.has(expected.uid)) return result("account_mismatch",{diagnostic});
  const identity={uid:expected.uid,identity_source:identitySource};
  if(!expected.bvid) return result("identity_verified",{...identity,diagnostic});
  if(expected.action==="archives_once"){
    return (async()=>{
      try{
        const response=await fetch("/x/web/archives?status=is_pubing%2Cpubed%2Cnot_pubed&pn=1&ps=30&coop=1",
          {credentials:"include",cache:"no-store",signal:AbortSignal.timeout(3500)});
        const stop={401:"login",403:"forbidden",429:"rate_limit"}[response.status];
        if(stop)return result(stop,{http_status:response.status});
        if(!response.ok||!response.headers.get("content-type")?.includes("application/json"))
          return result("archives_unconfirmed",{...identity,http_status:response.status});
        const body=await response.json();
        if(body?.code===-101)return result("login_required");
        if(body?.code!==0||!Array.isArray(body.data?.arc_audits))return result("archives_unconfirmed",identity);
        const rows=body.data.arc_audits.filter(item=>item?.Archive?.bvid===expected.bvid);
        return result(rows.length===1?"work_verified_metric_missing":"work_unconfirmed",{
          ...identity,bvid:expected.bvid,verified_work_matches:rows.length,
          source:"bilibili_creator_archives",
          playback_field_observed:rows.length===1&&Number.isSafeInteger(rows[0].Archive?.stat?.view)
        });
      }catch{return result("archives_unconfirmed",identity);}
    })();
  }
  const labels="平均播放时长|人均观看时长|累计观看时长|平均观看时长|5秒完播率|点赞率|完播率|点击率|播放量|观看次数|展示量|曝光量|点赞数|点赞量|弹幕数|弹幕量|评论数|评论量|收藏数|收藏量|投币数|投币量|分享数|分享量|新增粉丝";
  const metricLabel=new RegExp("^(?:"+labels+")$");
  const combinedMetric=new RegExp("^("+labels+")\\s*[:：]?\\s*(.+)$");
  const fieldValue=/^(\d{1,3}(?:,\d{3})+|\d+)(\.\d+)?\s*(%|秒|分钟|小时|次|个|人)?$/;
  const exact=(label,raw)=>{
    const m=raw.match(fieldValue);
    if(!m||(!m[3]&&m[2])) return null;
    return {label,value:m[1].replace(/,/g,"")+(m[2]||""),unit:m[3]||null,raw};
  };
  const collect=root=>{
    const readings=new Map();
    const seen=new Set();
    const add=(label,raw)=>{
      const field=exact(label,raw);
      if(!field)return;
      if(!readings.has(label))readings.set(label,new Map());
      readings.get(label).set(JSON.stringify([field.value,field.unit]),field);
    };
    for(const node of found(root,'[aria-label],[title],span,dt,th,td,div,p')){
      const v=(node.getAttribute("aria-label")||node.getAttribute("title")||text(node)).trim();
      const m=v.match(combinedMetric);
      if(m)add(m[1],m[2]);
      if(metricLabel.test(v)){
        seen.add(v);
        if(node.nextElementSibling&&visible(node.nextElementSibling)) add(v,text(node.nextElementSibling));
      }else if(m&&/^(?:[-—]+|暂无数据|不可用)$/.test(m[2])){
        seen.add(m[1]);
      }
    }
    return {metrics:[...readings.values()].filter(v=>v.size===1).map(v=>[...v.values()][0]),
      ambiguous_labels:[...readings].filter(([,v])=>v.size>1).map(([label])=>label),
      unconfirmed_labels:[...seen].filter(label=>!readings.has(label))};
  };
  const canonicalLink=a=>{
    const url=new URL(a.href);
    return url.origin==="https://www.bilibili.com" &&
      url.pathname.replace(/\/$/,"").match(/^\/video\/(BV[a-zA-Z0-9]{10})$/)?.[1];
  };
  if(expected.surface==="analysis"){
    const workRoots=found(document,'main,[role="main"]').filter(n=>!n.parentElement?.closest('main,[role="main"]'));
    const workRoot=workRoots.length===1?workRoots[0]:null;
    if(!workRoot)return result("analysis_work_unconfirmed",{...identity,bvid:expected.bvid});
    const explicitWorks=new Set([
      workRoot.getAttribute("data-bvid"),
      ...found(workRoot,'[data-bvid]').map(node=>node.getAttribute("data-bvid")),
      ...found(workRoot,'a[href]').map(canonicalLink)
    ].filter(Boolean));
    if(explicitWorks.size!==1||!explicitWorks.has(expected.bvid))
      return result("analysis_work_unconfirmed",{...identity,bvid:expected.bvid,visible_work_ids:explicitWorks.size});
    const values=collect(workRoot);
    return result(values.metrics.length?"observed":"analysis_metrics_unconfirmed",
      {...identity,bvid:expected.bvid,source:"bilibili_creator_analysis",...values});
  }
  const anchors=found(document,'a[href]').filter(a=>canonicalLink(a)===expected.bvid);
  const candidates=new Map(anchors.flatMap(a=>{
    const row=a.closest('tr,[role="row"],[data-bvid],.article-item,.video-item');
    if(!row||!visible(row)||row.getAttribute("data-bvid")&&row.getAttribute("data-bvid")!==expected.bvid) return [];
    return [[row,a]];
  }));
  if(candidates.size!==1) return result("work_unconfirmed",{...identity,bvid:expected.bvid});
  const [row,link]=[...candidates][0];
  const values=collect(row);
  const plays=values.metrics.find(m=>m.label==="播放量"&&/^\d+$/.test(m.value)&&[null,"次"].includes(m.unit));
  const entryName=/^(?:数据分析|稿件分析|稿件数据|数据详情|查看数据)$/;
  const entries=found(row,'a[href],button,[role="button"]').filter(a=>entryName.test(named(a)));
  const analysisUrls=[...new Set(entries.filter(a=>a.matches('a[href]')).flatMap(a=>{
    const url=new URL(a.href);
    const ids=[...url.searchParams].filter(([key])=>key.toLowerCase()==="bvid").map(([,value])=>value);
    ids.push(...(url.pathname.match(/(?:^|\/)BV[a-zA-Z0-9]{10}(?=\/|$)/g)||[]).map(id=>id.replace(/^\//,"")));
    return url.origin===location.origin&&!url.username&&!url.password&&
      /^\/platform\/[\w/-]*(?:analysis|analytics|data)[\w/-]*$/i.test(url.pathname)&&
      ids.length>0&&ids.every(id=>id===expected.bvid)?[url.href]:[];
  }))];
  return result(values.metrics.length?"observed":"metric_unconfirmed",
    {...identity,bvid:expected.bvid,...(plays?{label:plays.label,value:plays.value}:{}),
      title:text(link).slice(0,200),source:"bilibili_creator_visible_work_row",...values,
      analysis_entry:entries.length===1&&analysisUrls.length===1?
        {status:"identified",url:analysisUrls[0]}:{status:entries.length?"analysis_entry_unconfirmed":"analysis_entry_not_visible",
          visible_controls:entries.length,safe_links:analysisUrls.length}});
})
