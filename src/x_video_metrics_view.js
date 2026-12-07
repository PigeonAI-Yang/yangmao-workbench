(function (expected) {
  const result = (status, detail = {}) => JSON.stringify({status, ...detail});
  if (location.href !== expected.url || document.readyState === "loading") return result("analytics_route_unconfirmed");
  const visible = el => el instanceof HTMLElement && el.getClientRects().length &&
    !el.closest('[hidden],[aria-hidden=true]') && getComputedStyle(el).visibility === "visible";
  const find = (root, selector) => [...root.querySelectorAll(selector)].filter(visible);
  const text = el => (el.innerText || el.textContent || "").trim();
  const platformText = find(document,'h1,h2,[role=alert],[role=dialog] [role=heading]')
    .filter(el=>!el.closest('article,[data-testid=tweetText]')).map(text);
  if (find(document,'iframe[src*="arkoselabs"],iframe[src*="recaptcha"]').length ||
      platformText.some(t=>/^(?:verify (?:your identity|you are human)|prove you are human|完成安全验证|验证你的身份)[.!。]?$/.test(t.toLowerCase())))
    return result("verification_required");
  if (find(document,'input[autocomplete=current-password]').length ||
      platformText.some(t=>/^(?:sign in to x|log in to x|登录 x)[.!。]?$/i.test(t))) return result("login_required");
  if (platformText.some(t=>/^(?:too many requests|rate limit exceeded|请求过于频繁)[.!。]?$/i.test(t))) return result("rate_limit");
  if (platformText.some(t=>/^(?:forbidden|access denied|访问被拒绝)[.!。]?$/i.test(t))) return result("forbidden");

  const switchers=find(document,'[data-testid=SideNav_AccountSwitcher_Button]');
  const accounts=switchers.length===1?[...new Set(text(switchers[0]).split(/\s+/)
    .filter(t=>/^@[a-z\d_]{1,15}$/i.test(t)).map(t=>t.toLowerCase()))]:[];
  if (accounts.length!==1) return result("account_unconfirmed");
  if (accounts[0]!==expected.account) return result("account_mismatch",{account:accounts[0]});

  const names=/^(?:Post analytics|帖子分析|貼文分析|推文分析|帖子数据|貼文數據)$/i;
  const sheets=find(document,'[role=dialog],[role=region],section').filter(root=>{
    const labels=find(root,'h1,h2,[role=heading]').filter(el=>!el.closest('article')).map(text);
    return names.test((root.getAttribute("aria-label")||"").trim()) || labels.some(label=>names.test(label));
  });
  const leaves=sheets.filter(root=>!sheets.some(other=>root!==other && root.contains(other)));
  if (leaves.length!==1) return result("analytics_surface_unconfirmed",{account:accounts[0]});
  const root=leaves[0];
  const cards=find(root,'article[data-testid=tweet],article[data-testid=post]');
  const uses=cards.flatMap(card=>{
    const names=find(card,'[data-testid=User-Name]');
    if(names.length!==1) return [];
    const author=names[0].cloneNode(true);
    author.querySelectorAll('time').forEach(el=>el.remove());
    if(!text(author).split(/\s+/).some(handle=>handle.toLowerCase()===expected.account)) return [];
    return find(card,'a[href]').flatMap(a=>{
      const time=find(a,'time[datetime]');
      if(a.href!==expected.post || time.length!==1) return [];
      const date=time[0].getAttribute("datetime");
      if(!Number.isFinite(Date.parse(date))||
          Math.floor(Date.parse(date)/1000)!==Math.floor(Date.parse(expected.published_at)/1000))return [];
      return [{date}];
    });
  });
  if(uses.length!==1) return result("work_unconfirmed",{account:accounts[0],matching_posts:uses.length});

  const labels=new Map([
    ["展示量","x_impressions"],["Impressions","x_impressions"],
    ["视频浏览量","x_video_views"],["影片瀏覽量","x_video_views"],["Video views","x_video_views"],
    ["独立浏览量","x_unique_views"],["獨立瀏覽量","x_unique_views"],["Unique views","x_unique_views"],["Unique viewers","x_unique_views"]
  ]);
  const parsed=raw=>{
    const m=raw.match(/^(\d+|\d{1,3}(?:[,\u00A0\u202F ]\d{3})+)(?:\s*(次|人|views?|viewers?|impressions?))?$/i);
    if(!m)return null;
    const v=Number(m[1].replace(/[,\u00A0\u202F ]/g,""));
    return Number.isSafeInteger(v)?{value:v,unit:m[2]||null}:null;
  };
  const foundRows=[];
  for(const label of find(root,'dt,span,p,div,th').filter(el=>
      !el.closest('article') && labels.has(text(el)) && ![...el.children].some(child=>text(child)===text(el)))){
    const raw=label.nextElementSibling && visible(label.nextElementSibling)?text(label.nextElementSibling):null;
    foundRows.push({label:text(label),metric:labels.get(text(label)),raw});
  }
  const metrics=[],gaps=[];
  for(const metric of new Set(labels.values())){
    const hits=foundRows.filter(row=>row.metric===metric);
    const value=hits.length===1&&hits[0].raw?parsed(hits[0].raw):null;
    if(value) metrics.push({...hits[0],...value});
    else gaps.push({metric,reason:hits.length>1?"ambiguous":hits.length?"not_exact":"not_visible"});
  }
  return result(metrics.length?"observed":"metrics_unconfirmed",{account:accounts[0],work_id:expected.work_id,
    published_at:uses[0].date,backend_url:location.href,metrics,gaps,surface:"post_analytics"});
})
