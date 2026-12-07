(function (scope) {
  const visible = n => n && n.getClientRects().length && !n.closest("[hidden],[aria-hidden='true']") &&
    getComputedStyle(n).visibility === "visible";
  const all=(node,s)=>[...node.querySelectorAll(s)].filter(visible);
  const text=n=>visible(n)?n.innerText.trim():null;
  const anchor=el=>el?.href?.split("#")[0]??null;
  const time=node=>{
    if(!node)return null;
    const raw=(node.getAttribute("datetime")||node.getAttribute("title")||"").trim();
    return /^\d{4}-\d{2}-\d{2}[T ]\d\d:\d\d:\d\d(?:\.\d+)?\s*(?:Z|[+-]\d\d:?\d\d)$/.test(raw)?raw:null;
  };
  const statusTexts=all(document,'h1,[role="alert"],[role="dialog"] h2').map(n=>(text(n)||"").toLowerCase());
  let stop=null;
  if(all(document,'iframe[src*="captcha"],iframe[src*="arkoselabs"],#challenge-form').length||
      statusTexts.some(s=>/^(verify your identity|verify you are human|just a moment[.]*|完成安全验证)$/.test(s)))stop="challenge";
  if(!stop&&(statusTexts.some(s=>/^(access denied|forbidden|you.ve been blocked by network security)$/.test(s))))stop="forbidden";
  if(!stop&&statusTexts.some(s=>/^(too many requests|rate limit exceeded)$/.test(s)))stop="rate_limit";
  if(!stop&&all(document,'input[autocomplete="current-password"]').length)stop="login";
  if(stop)return {url:location.href,stop};
  if(scope==="native:forum"){
    const links=all(document,".topic-list-item a.title,.item_title a.topic-link");
    const paging=all(document,".page_current,[aria-current='page']").filter(n=>/^\d+$/.test(text(n)||""));
    const number=paging.length===1?Number(text(paging[0])):null;
    const nextLinks=all(document,"a[rel='next'],a.page_normal").filter(n=>{
      if(n.rel==="next")return true;
      const u=new URL(n.href); return number!==null&&Number(u.searchParams.get("p"))===number+1;
    });
    const next=[...new Set(nextLinks.map(anchor))];
    const numbered=all(document,"a.page_normal").map(n=>Number(text(n))).filter(n=>Number.isSafeInteger(n)&&n>0);
    const items=links.slice(0,250).map(link=>{
      const parent=link.closest(".topic-list-item,tr,.cell")||link.parentElement;
      const area=parent.querySelector(".topic-list-data.activity,.topic-last-activity,.topic_info,.activity");
      const timed=area?[area,...all(area,"time[datetime],span[title],a[title],[data-time]")].map(n=>{
        const epoch=location.hostname==="linux.do"?n.getAttribute("data-time"):null;
        return time(n)||(/^\d{10}(?:\d{3})?$/.test(epoch||"")?new Date(Number(epoch)*(epoch.length===10?1000:1)).toISOString():null);
      }).find(Boolean):null;
      const count=parent.querySelector(".count_livid,.posts-map .number,.posts .number");
      return {title:text(link),url:anchor(link),active_at:timed||null,
        pinned:!!(parent.matches(".pinned,.pinned-globally")||parent.querySelector(".fa-thumb-tack,.d-icon-thumbtack")),
        reported_replies:count?text(count):null};
    });
    return {url:location.href,items,page:number,next:next.length===1?next[0]:null,
      tail:number!==null&&numbered.length>0&&number===Math.max(number,...numbered)&&next.length===0};
  }
  if(scope==="native:topic"){
    const body=all(document,"#post_1 .cooked,article[data-post-number='1'] .cooked,.topic_content");
    const roots=[...new Set(body)];
    const row=roots.length===1?roots[0]:null;
    const content=text(row);
    const replies=all(document,".cell[id^='r_'] .reply_content,#topic article:not([data-post-number='1']) .cooked,.topic-post:not(:first-child) .cooked")
      .slice(0,60).map(n=>text(n)?.slice(0,4000)).filter(Boolean);
    return {url:location.href,title:document.title,body:content?.slice(0,24000)??null,
      body_truncated:(content?.length||0)>24000,replies,
      links:row?all(row,"a[href]").slice(0,80).map(anchor):[]};
  }
  if(scope==="native:hn"){
    const stories=all(document,"tr.athing").slice(0,30).flatMap(row=>{
      const label=row.querySelector(".titleline > a");
      const id=row.id;
      if(!label||!/^\d+$/.test(id))return [];
      const age=row.nextElementSibling?.querySelector("span.age");
      return [{id,title:text(label),url:anchor(label),item_url:new URL("/item?id="+id,location.origin).href,
        age:time(age),comments:text(row.nextElementSibling?.querySelector("a[href^='item?id=']:last-child"))}];
    });
    return {url:location.href,title:document.title,stories};
  }
  if(scope==="topic"){
    const blocks=all(document,".topic_content,#post_1 .cooked,article[data-post-number='1'] .cooked,[data-intake-topic-body]");
    const body=blocks.length===1?blocks[0]:null;
    const replies=all(document,".cell[id^='r_'] .reply_content,.topic-post:not(:first-child) .cooked,[data-intake-reply]")
      .map(n=>({text:text(n),time:time(n.closest(".cell,.topic-post")?.querySelector("time,span[title]"))})).filter(r=>r.text);
    const root=body?.closest("article,.box,.topic-post,main")||document;
    return {url:location.href,title:document.title,body:text(body),replies,
      posted_at:time(root.querySelector("time[datetime],small span[title]")),
      links:body?all(body,"a[href]").map(anchor):[],media:body?all(body,"img[src],video[src]").map(n=>n.currentSrc||n.src):[]};
  }
  if(scope==="forum"){
    const rows=all(document,".topic-list-item a.title,.item_title a.topic-link,[data-intake-topic]");
    const curr=all(document,".page_current,[aria-current='page']").map(n=>text(n)).filter(Boolean);
    const next=all(document,"a[rel='next'],a.page_normal").filter(n=>n.rel==="next"||/^(下一页|next|❯|›)$/i.test(text(n)||""));
    const items=rows.map(link=>{
      const parent=link.closest(".topic-list-item,tr,.cell,article")||link.parentElement;
      const area=parent.querySelector(".activity,.topic-last-activity,.topic_info,[data-topic-activity]")||parent;
      const timestamp=all(area,"time[datetime],span[title]").map(time).find(Boolean);
      return {title:text(link),url:anchor(link),active_at:timestamp||null,
        pinned:!!(parent.matches(".pinned,.pinned-globally,[data-pinned=true]")||parent.querySelector(".fa-thumb-tack,.d-icon-thumbtack")),
        reported_replies:text(parent.querySelector(".count_livid,.posts-map .number,[data-reply-count]"))};
    });
    return {url:location.href,items,next:next.length===1?anchor(next[0]):null,page:curr.length===1?curr[0]:null,
      tail:all(document,"[data-listing-end='true']").length===1};
  }
  if(scope==="reddit"){
    const rows=all(document,"shreddit-post,[data-intake-reddit]");
    const posts=rows.slice(0,3).map(n=>({title:n.getAttribute("post-title")||text(n.querySelector("h1,h2,a[slot='title']")),
      url: n.getAttribute("permalink")?new URL(n.getAttribute("permalink"),location.href).href:anchor(n.querySelector("a[href*='/comments/']")),
      posted_at:n.getAttribute("created-timestamp")||time(n.querySelector("time[datetime]")),
      score:n.getAttribute("score"),comment_count:n.getAttribute("comment-count")}));
    return {url:location.href,posts};
  }
  if(scope==="reddit_topic"){
    const post=all(document,"shreddit-post,[data-intake-reddit]");
    if(post.length!==1)return {url:location.href,body:null};
    return {url:location.href,title:post[0].getAttribute("post-title"),
      body:text(post[0].querySelector('[slot="text-body"],[data-post-body],.md')),
      posted_at:post[0].getAttribute("created-timestamp"),visible_replies:all(document,"shreddit-comment").slice(0,30)
        .map(n=>text(n.querySelector('[slot="comment"],.md'))).filter(Boolean)};
  }
  return {url:location.href,title:document.title,text:text(document.querySelector("main,[role='main'],#hnmain"))?.slice(0,8000)??null};
})
