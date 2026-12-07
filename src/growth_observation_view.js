(function (expected) {
  const out=(status,fields={})=>JSON.stringify({status,...fields});
  const visible=e=>e?.isConnected && e.getClientRects().length && !e.closest('[hidden],[aria-hidden="true"]') &&
    getComputedStyle(e).visibility==="visible";
  const all=(root,selector)=>[...root.querySelectorAll(selector)].filter(visible);
  const one=(root,selector)=>{const a=all(root,selector);return a.length===1?a[0]:null;};
  const text=e=>(e?.innerText||e?.textContent||"").trim();
  const name=e=>(e.getAttribute("aria-label")||text(e)).trim();
  const route=e=>{try{const u=new URL(e.href);return u.origin===location.origin?u.pathname:null;}catch{return null;}};
  const path=location.pathname.replace(/\/$/,"");
  if(/^\/(?:login|i\/flow\/login)(?:\/|$)/.test(path))return out("login");
  if(/^\/account\/access(?:\/|$)/.test(path))return out("challenge");
  if(location.origin!==expected.origin||path!==expected.path)return out("wrong_page");
  const alerts=all(document,'[role="alert"],[role="dialog"] h1,[role="dialog"] h2,main h1,main h2').map(text);
  if(all(document,'iframe[src*="arkoselabs"],iframe[src*="hcaptcha.com"],iframe[src*="recaptcha"]').length ||
      alerts.some(s=>/^(?:verify your identity|prove you are human|完成安全验证|验证你的身份)[.!。]?$/i.test(s)))return out("challenge");
  if(all(document,'input[autocomplete="current-password"]').length ||
      alerts.some(s=>/^(?:sign in to x|log in to x|登录 x)[.!。]?$/i.test(s)))return out("login");
  if(alerts.some(s=>/^(?:rate limit exceeded|too many requests|请求过于频繁)[.!。]?$/i.test(s)))return out("rate_limit");
  if(alerts.some(s=>/^(?:access denied|forbidden|访问被拒绝)[.!。]?$/i.test(s)))return out("forbidden");
  if(document.readyState==="loading")return out("loading");
  const switcher=one(document,'[data-testid="SideNav_AccountSwitcher_Button"]');
  const handles=[...new Set(text(switcher).match(/@[\w]{1,15}\b/g)?.map(s=>s.toLowerCase())||[])];
  if(handles.length!==1||handles[0]!==expected.account)return out(handles.length===1?"account_mismatch":"account_unconfirmed");
  const column=one(document,'[data-testid="primaryColumn"]');
  if(!column)return out("page_unconfirmed");
  function profileRelationship(handle) {
    const identities=all(column,'[data-testid="UserName"]').filter(e=>!e.closest('article,[data-testid="UserCell"]'));
    if(identities.length!==1||!all(identities[0],'[dir="ltr"]').some(e=>text(e).toLowerCase()==="@"+handle))
      return {status:"profile_unconfirmed"};
    for(let box=identities[0].parentElement;box&&box!==column;box=box.parentElement){
      if(box.querySelector('article,[data-testid="UserCell"]'))break;
      const anchors=all(box,'a[href]').map(route);
      if(!anchors.includes("/"+handle+"/following")||
         !anchors.some(p=>["/"+handle+"/followers","/"+handle+"/verified_followers"].includes(p)))continue;
      const buttons=all(box,'button[data-testid$="-follow"],button[data-testid$="-unfollow"]')
        .filter(e=>!e.disabled&&e.getAttribute("aria-disabled")!=="true");
      const relation=buttons.length===1?buttons[0].getAttribute("data-testid").match(/^([1-9]\d{0,23})-(follow|unfollow)$/):null;
      if(!relation)break;
      const badges=all(identities[0],'[data-testid="userFollowIndicator"]').map(text).filter(
        s=>/^(Follows you|关注了你|已关注你|關注了你|已關注你)[.!。]?$/i.test(s));
      return {status:"relationship",uid:relation[1],handle,
        viewer_relationship:relation[2]==="unfollow"?"following":"not_following",
        followback:badges.length===1?"confirmed":"unknown",
        followback_label:badges.length===1?badges[0]:null};
    }
    return {status:"uid_unconfirmed"};
  }
  if(expected.mode==="relationship"){
    const {status,...observation}=profileRelationship(expected.handle);
    return out(status,observation);
  }
  const articles=all(column,"article").filter(a=>!a.parentElement.closest('article')).slice(0,60);
  const cards=articles.flatMap(article=>{
    const outside=e=>!e.closest('[data-testid="quoteTweet"],[data-testid="tweetText"]');
    const times=all(article,'time[datetime]').filter(outside);
    const authors=all(article,'[data-testid="User-Name"]').filter(outside);
    const p=times.length===1?route(times[0].closest('a[href]')):null;
    const found=p?.match(/^\/([A-Za-z0-9_]{1,15})\/status\/([1-9]\d{14,19})$/);
    if(!found||authors.length!==1||!(text(authors[0]).toLowerCase().match(/@[\w]{1,15}\b/g)||[]).includes("@"+found[1].toLowerCase()))
      return [];
    const body=all(article,'[data-testid="tweetText"]').filter(e=>!e.closest('[data-testid="quoteTweet"]'));
    const context=all(article,'[data-testid="socialContext"]').filter(outside).map(text);
    const replies=all(article,'[data-testid="replyingTo"],div:has(>a[href]),span:has(>a[href])').filter(outside)
      .filter(e=>/^(Replying to\s+|正在回复|正在回覆|回复给|回覆給|回复\s*@|回覆\s*@)/i.test(text(e)));
    const peer=replies.flatMap(e=>all(e,'a[href]').map(a=>{
      const u=route(a)?.match(/^\/([A-Za-z0-9_]{1,15})$/)?.[1]?.toLowerCase();
      return u&&text(a).toLowerCase()==="@"+u?u:null;
    })).find(Boolean)||null;
    return [{path:p,handle:found[1].toLowerCase(),id:found[2],timestamp:times[0].getAttribute("datetime"),
      text:body.length===1?text(body[0]).slice(0,2000):"",
      verified:all(authors[0],'[data-testid="icon-verified"]').length===1,
      pinned:context.some(s=>/^(Pinned|置顶|已置顶|已置頂)$/i.test(s)),
      repost:context.some(s=>/\breposted$|转发了|轉發了|已转发|已轉發/i.test(s)),peer}];
  });
  if(expected.mode==="home")return cards.length?out("home",{cards:cards.filter(c=>!c.repost&&!c.pinned&&!c.peer)}):out("loading");
  if(expected.mode==="thread"){
    const roots=cards.filter(c=>c.path===expected.path);
    if(roots.length!==1||!roots[0].text)return out("thread_unconfirmed");
    const latest=/^(latest(?: replies)?|most recent(?: replies)?|most recent first|最新(?:的)?(?:回复|回覆|回復)?|按时间排序)$/i;
    const sort=/^(sort(?: replies)?|relevant|most relevant|likes|回复排序|回覆排序|相关|最相关|热门回复)$/i;
    const menus=all(document,'[role="menu"],[role="listbox"]');
    const choices=menus.flatMap(m=>all(m,'[role="menuitem"],[role="menuitemradio"],[role="option"]')).filter(e=>latest.test(name(e)));
    const controls=all(column,'button,[role="button"],[role="tab"]').filter(e=>!e.closest('article'));
    const selected=e=>["aria-checked","aria-selected","aria-pressed"].some(k=>e.getAttribute(k)==="true");
    const recency=new URL(location.href).searchParams.getAll("sort_replies");
    const active=controls.filter(e=>(latest.test(name(e))||sort.test(name(e)))&&selected(e));
    const confirmed=active.length<=1 && !active.some(e=>!latest.test(name(e))) &&
      (recency.length===1&&recency[0]==="recency" || active.length===1);
    if(!confirmed){
      const trigger=controls.filter(e=>e.getAttribute("aria-haspopup")==="menu"&&sort.test(name(e)));
      const eligible=e=>!e.disabled&&e.getAttribute("aria-disabled")!=="true"&&!e.closest('a[href],form');
      if(expected.action==="sort_menu"&&menus.length===0&&trigger.length===1&&eligible(trigger[0])) {
        trigger[0].click();return out("sort_menu_sent");
      }
      if(expected.action==="sort_latest"&&menus.length===1&&choices.length===1&&eligible(choices[0])) {
        choices[0].click();return out("sort_latest_sent");
      }
      return out("latest_sort_unconfirmed",{can_open:menus.length===0&&trigger.length===1,can_choose:menus.length===1&&choices.length===1});
    }
    const candidates=cards.slice(cards.findIndex(c=>c.path===expected.path)+1)
      .filter(c=>c.path!==expected.path&&!c.pinned&&!c.repost&&c.text);
    const replies=candidates.filter(c=>c.peer===roots[0].handle);
    return out("thread",{root:roots[0],replies,context_unconfirmed:candidates.length-replies.length});
  }
  const handle=expected.handle;
  const relation=profileRelationship(handle);
  if(relation.status!=="relationship")return out(relation.status);
  if(relation.viewer_relationship==="following")return out("already_followed");
  const rows=cards.filter(c=>c.handle===handle&&!c.pinned&&!c.repost&&c.timestamp)
    .map(c=>({id:c.id,timestamp:c.timestamp,reply:!!c.peer,peer:c.peer}));
  return out("profile",{uid:relation.uid,rows});
})
