(function (expected) {
  const fields = ["draft_id", "title", "paragraphs", "cover"];
  let platformAccount;
  const result = (type, fieldsOut = {}) => JSON.stringify({
    type,
    platform_account:platformAccount,
    ...fieldsOut,
    missing: fields.filter(key => fieldsOut[key] == null),
  });
  if (location.href !== expected.url) return result("changed");
  if (document.readyState === "loading" || document.visibilityState !== "visible")
    return result("unknown",{editor_readback:{status:document.readyState==="loading"?"loading":"document_not_visible",
      ready:document.readyState,visibility:document.visibilityState}});
  const visible = el => el instanceof HTMLElement && el.getClientRects().length > 0 &&
    !el.closest('[hidden], [aria-hidden="true"]') &&
    getComputedStyle(el).visibility === "visible" && el.getBoundingClientRect().width > 0;
  const found = (root, selector) => [...root.querySelectorAll(selector)].filter(visible);
  const single = (root, selector) => {
    const nodes = found(root, selector);
    return nodes.length === 1 ? nodes[0] : null;
  };
  const switcher=single(document,'[data-testid="SideNav_AccountSwitcher_Button"]');
  if (switcher) {
    const names=new Set((switcher.innerText||"").split(/\s+/).filter(n=>/^@[a-zA-Z0-9_]{1,15}$/.test(n)).map(n=>n.toLowerCase()));
    if(names.size===1) platformAccount=[...names][0];
  }
  const accountReady = platformAccount==="@example_workbench_account" || (!platformAccount && expected.account_confirmed);
  const messages = found(document, '[role="alert"],[role="dialog"] h1,[role="dialog"] h2,main h1,main h2')
    .filter(el => !el.closest('[contenteditable="true"]'))
    .map(el => (el.innerText || "").trim().toLowerCase());
  if (expected.challenge || found(document, 'iframe[src*="arkoselabs"],iframe[src*="hcaptcha.com"],iframe[src*="recaptcha"]').length ||
      messages.some(text => /^(verify (your identity|you are human)|prove you are human|complete the security check|完成安全验证|验证你的身份)[.!。]?$/.test(text)))
    return result("verification", {stop:"challenge"});
  if (expected.login || found(document, 'input[autocomplete="current-password"]').length ||
      messages.some(text => /^(sign in to x|log in to x|登录 x)[.!。]?$/.test(text)))
    return result("verification", {stop:"login"});
  if (messages.some(text => /^(rate limit exceeded|too many requests|请求过于频繁)[.!。]?$/.test(text)))
    return result("verification", {stop:"rate_limit"});
  if (messages.some(text => /^(access denied|forbidden|访问被拒绝)[.!。]?$/.test(text)))
    return result("verification", {stop:"forbidden"});
  if(expected.short_editor) {
    const compose=single(document,expected.fixture?'[data-short-body]':
      '[contenteditable="true"][data-testid="tweetTextarea_0"]');
    const root=compose?.closest('[role="dialog"]')||(expected.fixture?compose?.closest("main"):null);
    const pack=expected.pack;
    const normal=text=>text.replace(/[\u00a0\u202f]/g," ").replace(/\u200b/g,"");
    const body=compose?normal(compose.innerText).replace(/\n+$/,""):null;
    const attachment=root&&single(root,'[data-testid="attachments"]');
    const images=attachment?found(attachment,"img"):[]; 
    const read=body!==null&&root&&platformAccount==="@example_workbench_account";
    const matches=read&&pack?.body===body;
    if(expected.edit_action==="short_media_field"){
      const inputs=root?.querySelectorAll('input[type="file"][data-testid="fileInput"][accept*="image"]');
      const field=inputs?.length===1?inputs[0]:null;
      return matches&&pack.media&&!images.length&&!attachment&&field&&!field.disabled&&!field.files.length?field:null;
    }
    const response=(status,extra={})=>result("short_composer",{short_status:status,body_length:body===null?null:Array.from(body).length,
      media_visible:images.length===1&&images[0].complete&&images[0].naturalWidth>0,media_present:!!attachment,...extra});
    if(["fixture_check","fixture_submit"].includes(expected.edit_action)){
      const field=root&&single(root,"button[data-fixture-short-submit]");
      const expectedMedia=pack.media?.id;
      const mediaMatches=expectedMedia?images.length===1&&images[0].complete&&images[0].naturalWidth&&
        images[0].getAttribute("data-fixture-short-id")===expectedMedia:images.length===0&&!attachment;
      const ready=expected.fixture&&matches&&mediaMatches&&field&&!field.disabled&&
        field.getAttribute("data-fixture-short-submit")===pack.fixture_receipt_key;
      if(!ready)return response("unconfirmed",{fixture_submit:"not_dispatched"});
      if(expected.edit_action==="fixture_check")return response("body_matches",{fixture_submit:"ready"});
      field.click();
      return response("body_matches",{fixture_submit:"dispatched"});
    }
    if(!read) return response("composer_unconfirmed");
    if(!pack) return response("visible");
    if(!pack.body.startsWith(body)) return response("body_conflict");
    if(matches) return response("body_matches");
    if(expected.edit_action!=="short_text") return response("matching_prefix");
    if(attachment) return response("media_already_present");
    compose.focus({preventScroll:true});
    const caret=document.createRange();caret.selectNodeContents(compose);caret.collapse(false);
    const selection=document.getSelection();
    selection.removeAllRanges();selection.addRange(caret);
    if(document.activeElement!==compose||!selection.isCollapsed||!compose.contains(selection.focusNode))
      return response("focus_unconfirmed");
    const suffix=Array.from(pack.body.slice(body.length));
    const size=suffix.slice(0,72).at(-1)==="\n"?
      Math.min(96,(suffix.findIndex((char,i)=>i>=72&&char!=="\n")+1)||suffix.length):72;
    return response("ready",{native_input:{text:suffix.slice(0,size).join("")}});
  }
  const rowsOf = editor => {
    if (!editor) return [];
    const draftBlocks = found(editor,"[data-block='true']").filter(el =>
      !el.parentElement?.closest("[data-block='true']"));
    if(draftBlocks.length) return draftBlocks;
    const blocks=found(editor,"h2,h3,p,li,div,hr").filter(el =>
      (el.localName!=="div"||el.parentElement===editor&&!el.querySelector("h2,h3,p,li")) &&
      !el.parentElement?.closest("h2,h3,p,li"));
    if (blocks.length) return blocks;
    return [...editor.children].filter(el=>visible(el)&&el.matches("div"));
  };
  const structureOf = editor => {
    if (!editor) return null;
    const rows=rowsOf(editor);
    return (rows.length?rows:[editor]).flatMap(node => {
      if(node.matches("hr")) return [{kind:"hr",text:""}];
      const text = node.innerText.replace(/[\u00a0\u202f]/g," ").replace(/\u200b/g,"").trim();
      if (!text || node.querySelector("img,video")) return [];
      const heading = node.closest("h2,h3");
      const list = node.closest("li")?.closest("ul,ol");
      const kind = heading && editor.contains(heading) ? heading.localName :
        list && editor.contains(list) ? list.localName : "p";
      const marks=found(node,"a[href],strong,b,code,em,i").map(mark=>{
        const range=document.createRange();range.setStart(node,0);range.setEndBefore(mark);
        const start=range.toString().replace(/\u200b/g,"").length;
        const end=start+mark.textContent.replace(/\u200b/g,"").length;
        return mark.localName==="a"?{kind:"link",start,end,href:mark.getAttribute("href")}:
          {kind:mark.matches("code")?"code":mark.matches("em,i")?"em":"strong",start,end};
      });
      return [{kind,text,...(marks.length?{marks}:{})}];
    });
  };
  const persistedCover = node => node?.naturalWidth && node.complete &&
    (node.currentSrc||node.src).match(/^https:\/\/pbs\.twimg\.com\/media\/([A-Za-z0-9_-]+)(?:[.?:]|$)/)?.[1] || null;
  const sameStructure=(actual,approved)=>actual.length===approved.length&&actual.every((row,i)=>{
    const target=approved[i],a=row.marks||[],b=target.marks||[];
    return row.kind===target.kind&&row.text===target.text&&a.length===b.length&&
      a.every((m,j)=>["kind","start","end","href"].every(key=>m[key]===b[j][key]));
  });
  const bodyRows=editor=>rowsOf(editor).filter(e=>e.matches("hr")||(e.innerText.trim()&&!e.querySelector("img,video")));
  const inlineImages=editor=>found(editor,"img,video").map(img=>{
    const after=bodyRows(editor).filter(row=>!!(row.compareDocumentPosition(img)&Node.DOCUMENT_POSITION_FOLLOWING)).length;
    const id=expected.fixture&&img.complete&&img.naturalWidth?img.getAttribute("data-fixture-inline-id"):persistedCover(img);
    return {after,id};
  });
  const matchesInline=(rows,wanted)=>rows.length===wanted.length&&rows.every((r,i)=>r.id&&r.id===wanted[i].id&&r.after===wanted[i].after);
  const fixtureImageId=img=>img?.complete&&img.naturalWidth?
    (img.getAttribute("data-fixture-cover-id")||"fixture-cover"):null;
  if (expected.private_preview) {
    const root=single(document,expected.fixture?"main":'[data-testid="primaryColumn"]') ||
      (!expected.fixture&&single(document,"main"));
    const body=root&&single(root,'[data-testid="twitterArticleRichTextView"]');
    if(!body||platformAccount!=="@example_workbench_account") return result("private_preview_unconfirmed");
    const beforeBody=node=>!node.contains(body)&&
      !!(node.compareDocumentPosition(body)&Node.DOCUMENT_POSITION_FOLLOWING);
    const titles=found(root,'h1,h2,[role="heading"],[data-testid="twitterArticleTitle"]')
      .filter(node=>beforeBody(node)&&node.innerText.trim()===expected.pack.title);
    const images=found(root,expected.fixture?'img[data-fixture-preview-cover]':'img[src^="https://pbs.twimg.com/media/"]')
      .filter(beforeBody);
    const coverId=images.length===1?(expected.fixture&&images[0].complete&&images[0].naturalWidth?
      fixtureImageId(images[0]):persistedCover(images[0])):null;
    const structure=structureOf(body);
    const text=titles.length>0&&sameStructure(structure,expected.pack.blocks);
    const inline=inlineImages(body);
    return result("private_preview",{draft_id:expected.draft,text_matches:text,cover_media_id:coverId,
      inline_images:inline,inline_matches:matchesInline(inline,expected.pack.expected_inline||[]),
      matched_blocks:text?structure.length:null,
      cover_matches:expected.pack.cover?coverId!==null&&coverId===expected.pack.expected_cover_media_id:images.length===0});
  }
  if(expected.fixture_receipts) {
    const prefix=expected.page_origin+"/example_workbench_account/status/";
    const main=single(document,"main");
    const ids=main?found(main,'a[data-fixture-draft][href]').filter(a=>
      a.getAttribute("data-fixture-draft")===expected.pack.fixture_draft&&a.href.startsWith(prefix))
      .map(a=>a.href.slice(prefix.length)).filter(id=>/^[1-9][0-9]{14,19}$/.test(id)):[];
    return result("fixture_receipts",{received_post:ids.length===1?ids[0]:null});
  }
  if (expected.public_page) {
    const primary=single(document,expected.fixture?"main":'[data-testid="primaryColumn"]');
    const short=expected.fixture&&expected.pack.dispatch_channel==="x";
    const body=primary&&single(primary,short?'[data-fixture-short-post]':'[data-testid="twitterArticleRichTextView"]');
    if (!body) return result("public_unconfirmed");
    const outsideBefore = node => !node.contains(body) && !!(node.compareDocumentPosition(body)&Node.DOCUMENT_POSITION_FOLLOWING);
    const title = short||found(primary,'h1,h2,[role="heading"],[data-testid="twitterArticleTitle"]')
      .some(node=>outsideBefore(node)&&node.innerText.trim()===expected.pack.title);
    const author = found(primary,"a[href]").some(a=>outsideBefore(a)&&a.href.toLowerCase()===expected.page_origin+"/example_workbench_account");
    const stamps = found(primary,"time[datetime]").filter(outsideBefore).flatMap(node=>{
      const link=node.closest("a[href]");
      const prefix=expected.page_origin+"/example_workbench_account/status/";
      const id=link?.href.startsWith(prefix)?link.href.slice(prefix.length):"";
      return /^[1-9][0-9]{14,19}$/.test(id) ? [{id,at:node.dateTime}] : [];
    });
    const textMatches=title&&author&&(short?
      body.innerText.replace(/[\u00a0\u202f]/g," ").replace(/\u200b/g,"").replace(/\n+$/,"")===expected.pack.body:
      sameStructure(structureOf(body),expected.pack.blocks));
    if (!textMatches||stamps.length!==1 ||
      (location.pathname.startsWith("/example_workbench_account/status/")&&!location.pathname.endsWith("/"+stamps[0].id))) return result("public_unconfirmed");
    if(short){
      const attachments=found(primary,'img[data-fixture-public-short]');
      const id=attachments.length===1&&attachments[0].complete&&attachments[0].naturalWidth?
        attachments[0].getAttribute("data-fixture-short-id"):null;
      return result("public_short",{author:"example_workbench_account",text_matches:true,post_id:stamps[0].id,
        published_at:stamps[0].at,public_media:{short_count:attachments.length,short_id:id}});
    }
    const covers=found(primary,expected.fixture?'img[data-fixture-public-cover]':'img[src^="https://pbs.twimg.com/media/"]')
      .filter(outsideBefore);
    return result("public_article",{author:"example_workbench_account",title:expected.pack.title,text_matches:true,
      post_id:stamps[0].id,published_at:stamps[0].at,
      public_media:{inline:inlineImages(body),cover_count:covers.length,
        cover_id:covers.length===1?(expected.fixture?fixtureImageId(covers[0]):persistedCover(covers[0])):null,
        fixture:expected.fixture}});
  }
  if (expected.public_only) return result("public_unconfirmed");
  if (!expected.editor) {
    if (!expected.home) return result("home", {safe_to_leave: !found(document,'[role="dialog"]').length &&
      found(document,'[contenteditable="true"][data-testid="tweetTextarea_0"]').every(el=>!el.innerText.trim())});
    const main = single(document, "main,[role='main']");
    if (!main) return result("unknown");
    const labelOf = button => (button.getAttribute("aria-label") || button.innerText || "").trim();
    const usable = button => !button.disabled &&
      !button.closest('[aria-disabled="true"],[inert],[role="dialog"]') && !button.querySelector("a");
    const buttons = found(main, "button,[role='button']");
    const write = buttons.filter(button => (["撰写","Write"].includes(labelOf(button)) ||
      (labelOf(button)==="create" && platformAccount==="@example_workbench_account")) && usable(button));
    const prefix = expected.url + "/edit/";
    const draftId = href => href.startsWith(prefix) && /^[1-9][0-9]{0,23}$/.test(href.slice(prefix.length))
      ? href.slice(prefix.length) : null;
    const draftLinks=found(main,"a[href]").filter(a=>draftId(a.href));
    const matchDraft = title => {
      if (!title) return null;
      const normalize = text => (text || "").normalize("NFC").replace(/\s+/g," ").trim();
      const titleText = s => s && s.length<=300 && /[\p{L}\p{N}]/u.test(s) && !/(?:…|\.\.\.)$/.test(s) &&
        !/^(?:edit(?:\s+draft)?(?:[ :]|$)|draft$|untitled$|open$|查看|编辑|草稿$|未命名|无标题|編輯|\d{1,4}[-/年月日]|\d+\s*(?:min|[hm]|小时|分钟)\b)/i.test(s);
      const noDrafts = found(main,'p,[role="status"],h1,h2').some(el=>
        /^(?:no drafts(?: yet)?|you don.t have any drafts(?: yet)?|暂无草稿|没有草稿|尚無草稿)[.!。]?$/i.test(normalize(el.innerText)));
      const skeleton = found(main,'[aria-busy="true"],[role="progressbar"],[data-testid*="skeleton" i]').length>0;
      const listed_total=Math.max(0,...found(main,"[aria-rowcount],[aria-setsize]")
        .map(el=>Number(el.getAttribute("aria-rowcount")||el.getAttribute("aria-setsize"))).filter(Number.isFinite));
      const virtualMarker=found(main,'[data-virtualized],[data-virtualizer],[data-virtual-list]').length>0;
      const sources={links_named:0,labels_referenced:0,row_containers:0,nearby_titles:0};
      const tags={};
      const names = new Map();
      for (const link of draftLinks) {
        const parts=(link.innerText || "").split("\n").map(normalize).filter(Boolean);
        const headings=found(link,'h1,h2,h3,h4,[role="heading"],[data-testid="articleTitle"]').map(el=>normalize(el.innerText));
        const direct=[...headings,normalize(link.getAttribute("aria-label")),parts[0]].filter(titleText);
        if(direct.length) sources.links_named++;
        const references=(link.getAttribute("aria-labelledby")||"").split(/\s+/).filter(Boolean)
          .map(id=>document.getElementById(id)).filter(el=>el&&main.contains(el)&&visible(el))
          .map(el=>normalize(el.innerText)).filter(titleText);
        if(references.length) sources.labels_referenced++;
        const labels=[];
        for(let parent=link.parentElement, i=0;parent&&parent!==main&&i<4;parent=parent.parentElement,i++){
          const ids=new Set(found(parent,"a[href]").map(a=>draftId(a.href)).filter(Boolean));
          if(ids.size!==1) break;
          const outsideControl=el=>!link.contains(el)&&
            !el.closest('button,[role="button"],a,time,[data-testid*="timestamp" i]');
          let nearby=found(parent,'h1,h2,h3,h4,[role="heading"],[data-testid*="title" i]').filter(el=>
            outsideControl(el))
            .map(el=>normalize(el.innerText)).filter(titleText);
          if(!nearby.length && !direct.length && !references.length){
            const alternatives=[...new Set(found(parent,'[dir="auto"],span').filter(el=>
              outsideControl(el)&&!el.querySelector('[dir="auto"],span'))
              .map(el=>normalize(el.innerText)).filter(titleText))];
            if(alternatives.length===1) nearby=alternatives;
          }
          if(nearby.length || (i===0 && !direct.length && !references.length)) {
            const role=parent.getAttribute("role");
            const rowTag=["row","listitem","article","group","none","presentation"].includes(role)?role:parent.tagName.toLowerCase();
            tags[rowTag]=(tags[rowTag]||0)+1;
            sources.row_containers++;
          }
          if(nearby.length) { labels.push(...nearby); sources.nearby_titles++; break; }
        }
        const guesses=[...direct,...references,...labels];
        const id=draftId(link.href);
        const options=names.get(id)||new Set();
        guesses.forEach(name=>options.add(name));
        names.set(id,options);
      }
      const matches=[...names.entries()].filter(([,names])=>names.has(normalize(title))).map(([id])=>id);
      const unread=[...names.values()].filter(names=>names.size===0).length;
      const loading=document.readyState!=="complete"||skeleton||(!names.size&&!noDrafts);
      const virtualized=listed_total>names.size||virtualMarker;
      const unknown=unread>0||virtualized;
      const state=loading?"loading":matches.length>1?"ambiguous":matches.length===1?(unknown?"incomplete":"unique"):
        unknown?(expected.pack.first?"first_without_confirmed_match":"incomplete"):"not_found_visible";
      return {state,visible_rows:names.size,matched_rows:matches.length,unread_rows:unread,
        structure:{...sources,row_containers_by_type:tags,has_explicit_empty_state:noDrafts,
          has_loading_indicator:skeleton,listed_total:listed_total||null,virtualization_evidence:virtualized},
        object:state==="unique"?prefix+matches[0]:null};
    };
    const draft_match=matchDraft(expected.pack?.title);
    const ids=[...new Set([...main.querySelectorAll("a[href]")].map(a=>draftId(a.href)).filter(Boolean))];
    const approvedFirst=expected.pack?.first && ["not_found_visible","first_without_confirmed_match"].includes(draft_match?.state);
    const permitted=write.length===1 && accountReady && (!draft_match||approvedFirst);
    if (expected.edit_action==="plan_create")
      return result("drafts_home",{can_click_once:permitted,private_prior_draft_ids:ids,draft_match,
        new_draft_control:write.length===1,account_required:!accountReady});
    const listHeading = found(main,"h1,h2,[role='heading']").some(el=>
      /^(?:drafts|草稿|草稿箱)$/i.test(el.innerText.trim()));
    if (!expected.click_new_draft) {
      const visibleLinks=draftLinks.map(a=>draftId(a.href));
      const onlyPageHeading=found(main,"h1,[role='heading'][aria-level='1']")
        .filter(el=>!el.closest('a,[role="listitem"],article,[contenteditable]')&&!el.querySelector('a'));
      const title=onlyPageHeading.length===1?onlyPageHeading[0].innerText.trim().slice(0,96):null;
      const controls=buttons.filter(el=>!el.closest('a,[role="listitem"],article,[contenteditable]')).flatMap(el=>{
        const label=labelOf(el);
        return label.length>0&&label.length<=36&&/^(?:write|create|new|compose|撰写|撰寫|写|寫|新建|新增|建立|创建|創建|发表|發表|发布|發布)(?!.*[\n\r])/i.test(label)
          ? [{label,available:usable(el),recognized:write.includes(el)}] : [];
      }).slice(0,6);
      const observation={new_draft_control:write.length===1,draft_match,home_observation:{heading:title,controls,
        write_control_count:write.length,draft_list_heading:listHeading,visible_draft_links:new Set(visibleLinks).size,
        document_ready:document.readyState}};
      return result(write.length===1 || listHeading || visibleLinks.length>0 ? "drafts_home" : "articles_home_unconfirmed",observation);
    }
    const recorded=expected.pack?.prior_draft_ids;
    const sameBaseline=Array.isArray(recorded)&&recorded.length===ids.length&&ids.every(id=>recorded.includes(id));
    if (!permitted || !sameBaseline) return result("drafts_home", {new_draft_dispatched:false,
      draft_match,new_draft_control:write.length===1,account_required:!accountReady});
    write[0].click();
    return result("drafts_home", {new_draft_dispatched:true,prior_draft_ids:[...new Set(ids)]});
  }
  if (!expected.draft) return result("editor", {object_matched:false});

  const editors = found(document, expected.fixture ? "[data-draft-body]" :
    '[contenteditable="true"][data-testid="composer"],[contenteditable="true"][data-testid="articleBody"],.public-DraftEditor-content[contenteditable="true"],[contenteditable="true"][data-testid="longformRichTextComponent"]');
  const leaves = editors.filter(node => !editors.some(other => other !== node && node.contains(other)));
  const editor = leaves.length === 1 ? leaves[0] : null;
  const editorScope = editor?.closest('[data-testid="primaryColumn"]') || editor?.closest("main");
  const title = single(editorScope || document, expected.fixture ? "[data-draft-title]" :
    'textarea[placeholder="Add title"],textarea[placeholder="Add a title"],input[placeholder="Add a title"],textarea[placeholder="添加标题"],textarea[placeholder="新增標題"],input[placeholder="添加标题"],[data-testid="articleTitle"]');
  const cover = single(document, expected.fixture ? "[data-draft-cover]" :
    '[data-testid="articleCoverImage"],[data-testid="articleCoverImageContainer"]');
  const draftTitle = title ? (typeof title.value === "string" ? title.value : title.innerText).trim() : null;
  const structure = structureOf(editor);
  const pieces = editor ? (structure.length ? structure.map(b=>b.text) :
    editor.innerText.split(/\n+/).map(text => text.trim())).filter(Boolean) : null;
  const coverImage = cover && (cover instanceof HTMLImageElement ? cover :
    single(cover, "img"));
  const coverButtons=editorScope?found(editorScope,'button,[role="button"]').filter(el=>
    /^(?:Add photos? or videos?|添加照片或视频|新增相片或影片)$/i.test((el.getAttribute("aria-label")||el.innerText||"").trim())):[];
  const stableCovers=editorScope?found(editorScope,'img[src^="https://pbs.twimg.com/media/"],img[src^="blob:https://x.com/"]')
    .filter(el=>!editor.contains(el)&&(el.compareDocumentPosition(editor)&Node.DOCUMENT_POSITION_FOLLOWING)):[];
  const knownCover=stableCovers.length===1?stableCovers[0]:stableCovers.length===0?coverImage:null;
  const coverVisible = knownCover && visible(knownCover) && knownCover.complete && knownCover.naturalWidth > 0;
  const knownEmptyCover = !expected.fixture && coverButtons.length===1 && stableCovers.length===0 &&
    !found(document,'[role="dialog"]').length;
  const hasBodyMedia = editor && found(editor, "img,video,figure").length > 0;
  const statusNodes = found(document, 'main [role="alert"],main h1,main h2,main [data-testid="error-detail"],body > [role="alert"]')
    .filter(el=>!el.closest('[contenteditable="true"]'));
  const platformMessage=statusNodes.map(el=>(el.innerText||"").trim().replace(/\s+/g," ")).find(text=>
    /^(?:something went wrong|there was an error|出错了|出了点问题|发生错误|发生了错误|發生錯誤)(?:[.!。！]?\s*(?:try (?:again|reloading)|请(?:重试|刷新)|請(?:重試|重新整理))[.!。！]?)?[.!。！]?$/i.test(text));
  const editorReadback={
    status:platformMessage&&!title&&!editor?"platform_error":(!title||!editor)?"controls_missing":"fields_visible",
    ready:document.readyState, title_found:!!title, body_candidates:leaves.length, cover_field_found:!!cover||knownEmptyCover,
    account_visible:!!platformAccount,
    ...(platformMessage&&!title&&!editor?{platform_message:platformMessage}:{})
  };
  const type = draftTitle || pieces?.length || coverVisible || hasBodyMedia ? "existing_draft" :
    editor && title && (cover || knownEmptyCover) ? "empty_draft" : "editor";
  const pack = expected.pack;
  const titleMatches=pack&&title?draftTitle===pack.title:null;
  const bodyStructureMatches=pack&&editor?sameStructure(structure,pack.blocks):null;
  const textMatches = titleMatches==null||bodyStructureMatches==null?null:titleMatches&&bodyStructureMatches;
  const actualInline=editor?inlineImages(editor):[];
  const inlinePrefix=matchesInline(actualInline,pack?.expected_inline||[]);
  const inlineComplete=inlinePrefix&&actualInline.length===(pack?.images?.length||0);
  if(expected.edit_action==="fixture_submit"){
    if(!expected.fixture||platformAccount!=="@example_workbench_account"||!expected.draft||
       !textMatches||!inlineComplete||
       (pack.cover?!coverVisible||fixtureImageId(knownCover)!==pack.expected_cover_media_id:coverVisible))
      return result(type,{fixture_submit:"not_dispatched"});
    const control=single(editorScope,'button[data-fixture-article-submit]');
    if(!control||control.disabled||control.closest('[aria-disabled="true"],[inert],[role="dialog"]'))
      return result(type,{fixture_submit:"not_dispatched"});
    control.click();
    return result(type,{fixture_submit:"dispatched",draft_id:expected.draft});
  }
  if (editorReadback.status==="platform_error") return result("editor_unavailable",{
    draft_id:expected.draft,object_matched:true,editor_readback:editorReadback,text_matches:null});
  if (expected.edit_action==="verify_match")
    return result("editor",{object_matched:!!expected.draft,matched_package:textMatches,author_matched:platformAccount==="@example_workbench_account"});
  let method, operationDetail;
  const nativeRoute = !expected.fixture || !!editorScope?.hasAttribute("data-ym-native-input");
  const normalize = s => (s||"").replace(/\u200b/g,"").replace(/\s+/g," ").trim();
  const prefix=()=>{
    if (!pack || !editor || !title || hasBodyMedia) return null;
    const approved=pack.blocks;
    const rows=rowsOf(editor);
    const rowText=node=>node.innerText.replace(/[\u00a0\u202f]/g," ").replace(/\u200b/g,"").replace(/\n+$/,"");
    const meaningful=(rows.length?rows:[editor]).filter(row=>normalize(rowText(row)));
    if(meaningful.length!==structure.length || rows.slice(0,-1).some(row=>!normalize(rowText(row))) ||
       (!rows.length&&editor.children.length>0&&!Array.from(editor.children).every(el=>el.localName==="br"))) return null;
    let done=0;
    while(done<structure.length && done<approved.length &&
      structure[done].text===approved[done].text) done++;
    const tail=meaningful.slice(done).map(rowText);
    if (tail.length>1 || (tail.length===1 && (done>=approved.length ||
        !approved[done].text.startsWith(tail[0]) || meaningful.at(-1)!==(rows.at(-1)||editor)))) return null;
    return {done,tail:tail[0]||"",rows,meaningful,expected:approved.length};
  };
  const checkpoint=prefix();
  const titleSafe=!!pack&&typeof title?.value==="string"&&pack.title.startsWith(title.value);
  const checkpointSummary=checkpoint&&titleSafe?{
    matched_blocks:checkpoint.done,tail_length:Array.from(checkpoint.tail).length,
    total_blocks:checkpoint.expected,title_length:Array.from(title.value).length,
    title_complete:title.value===pack.title,empty_tail:!!checkpoint.rows.length&&
      !normalize(checkpoint.rows.at(-1).innerText)
  }:null;
  const focusRow=(row,end=true)=>{
    row.scrollIntoView({block:"nearest"});
    editor.focus({preventScroll:true});
    const caret=document.createRange();
    const textNodes=document.createTreeWalker(row,NodeFilter.SHOW_TEXT);
    let node=textNodes.nextNode(),anchor=node;
    if(end) while((node=textNodes.nextNode())) anchor=node;
    if(anchor) caret.setStart(anchor,end?anchor.length:0);
    else { caret.selectNodeContents(row); caret.collapse(!end); }
    caret.collapse(true);
    const selection=document.getSelection();
    selection.removeAllRanges(); selection.addRange(caret);
    return document.activeElement===editor &&
      selection.isCollapsed && row.contains(selection.focusNode);
  };
  if (["inline_focus","inline_open","inline_picker","inline_field"].includes(expected.edit_action)) {
    const response=status=>result(type,{object_matched:true,draft_id:expected.draft,inline_control:status});
    const after=pack.upload_after;
    const anchor=editor&&bodyRows(editor)[after-1];
    if (!anchor||platformAccount!=="@example_workbench_account"||!textMatches||!inlinePrefix||inlineComplete||
        pack.images[actualInline.length]?.after!==after) return expected.edit_action==="inline_field"?null:response("not_ready");
    const rows=rowsOf(editor);
    const slot=rows[rows.indexOf(anchor)+1];
    const blank=slot&&!slot.matches("hr")&&!slot.innerText.trim()&&!slot.querySelector("img,video");
    const dialogs=found(document,'[role="dialog"],[data-testid="sheetDialog"]');
    if(expected.edit_action==="inline_focus") {
      if(dialogs.length)return response("dialog_present");
      return focusRow(blank?slot:anchor)?response(blank?"slot_focused":"enter_needed"):response("focus_unconfirmed");
    }
    if(expected.edit_action==="inline_open") {
      if(!blank||!slot.contains(document.getSelection()?.focusNode)||dialogs.length)return response("slot_unconfirmed");
      const buttons=found(editorScope||document,'button,[role="button"]').filter(e=>!e.disabled&&
        /^(?:Add media content|添加媒体内容|新增媒體內容)$/i.test((e.getAttribute("aria-label")||"").trim()));
      if(buttons.length!==1)return response("media_control_unconfirmed");
      buttons[0].click();return response("menu_opened");
    }
    if(expected.edit_action==="inline_picker") {
      const menus=found(document,'[role="menu"]');
      const controls=menus.length===1?found(menus[0],'button,[role="menuitem"]').filter(e=>!e.disabled&&
        /^(?:Media|媒体|媒體)$/i.test((e.getAttribute("aria-label")||e.innerText||"").trim())):[];
      if(controls.length!==1)return response("media_menu_unconfirmed");
      controls[0].click();return response("picker_opened");
    }
    const pickers=dialogs.filter(d=>found(d,'button[aria-label="添加照片或视频"],button[aria-label="Add photos or video"]').length===1);
    const inputs=pickers.length===1?pickers[0].querySelectorAll('input[type="file"][accept*="image"]'):[];
    const input=inputs.length===1?inputs[0]:null;
    return input&&!input.disabled&&!input.multiple&&!input.files.length?input:null;
  }
  if (expected.edit_action==="format_native") {
    const response=(disposition,index)=>result(type,{draft_id:expected.draft,object_matched:true,
      editor_readback:editorReadback,text_checkpoint:checkpointSummary,format_disposition:disposition,format_index:index});
    if(platformAccount!=="@example_workbench_account"||!checkpointSummary?.title_complete||
      checkpoint.done!==checkpoint.expected||found(document,'[role="dialog"]').length)
      return response("text_unconfirmed");
    const index=structure.findIndex((b,i)=>b.kind!==pack.blocks[i].kind);
    if(index<0) return response("aligned");
    const labels={
      h2:/^(?:标题|標題|大标题|一级标题|标题\s*1|Heading(?:\s*1)?|Title)$/i,
      h3:/^(?:副标题|副標題|小标题|二级标题|标题\s*2|Subheading|Heading\s*2)$/i,
      p:/^(?:正文|Normal(?: text)?|Paragraph)$/i,
      ol:/^(?:Numbered list|Ordered list|有序列表|编号列表|編號清單)$/i,
      ul:/^(?:Bulleted list|Bullet list|Unordered list|无序列表|项目符号列表|項目符號清單)$/i,
    };
    const labelOf=node=>(node.getAttribute("aria-label")||node.innerText||node.getAttribute("title")||"").trim();
    const enabled=node=>!node.disabled&&!node.closest('[aria-disabled="true"],[inert]');
    const buttons=found(editorScope||document,'button,[role="button"]').filter(el=>enabled(el)&&!editor.contains(el));
    const kind=pack.blocks[index].kind;
    const menus=found(document,'[role="menu"],[role="listbox"],[data-testid="Dropdown"]');
    const options=menus.length===1?found(menus[0],'[role="option"],[role="menuitem"],button')
      .filter(el=>enabled(el)&&labels[kind].test(labelOf(el))):[];
    if (menus.length) {
      if(options.length!==1||expected.pack?.format_index!==index||
        !checkpoint.meaningful[index].contains(document.getSelection()?.focusNode))
        return response("format_control_unconfirmed");
      options[0].click();
      return response("format_dispatched",index);
    }
    if(!focusRow(checkpoint.meaningful[index],false)) return response("focus_unconfirmed");
    const direct=buttons.filter(el=>labels[kind].test(labelOf(el)));
    if ((kind==="ol"||kind==="ul") && direct.length===1) {
      direct[0].click();
      return response("format_dispatched",index);
    }
    const style=buttons.filter(el=>Object.values(labels).slice(0,3).some(re=>re.test(labelOf(el)))||
      /^(?:Text style|文本样式|文字樣式)$/i.test(labelOf(el)));
    if(style.length!==1)return response("format_control_unconfirmed");
    style[0].click();
    return result(type,{draft_id:expected.draft,object_matched:true,format_disposition:"style_opened",format_index:index});
  }
  if (expected.edit_action==="prepare_native_text") {
    const base={draft_id:expected.draft,object_matched:true,editor_readback:editorReadback,
      platform_account:platformAccount,text_checkpoint:checkpointSummary};
    if (platformAccount!=="@example_workbench_account"||!checkpointSummary||title.disabled||title.readOnly||
        found(document,'[role="dialog"]').length)
      return result(type,{...base,native_input:{disposition:"prefix_unconfirmed"}});
    if (!checkpointSummary.title_complete) {
      title.focus();
      title.setSelectionRange(title.value.length,title.value.length);
      if (document.activeElement===title) return result(type,{...base,native_input:{
        disposition:"ready",target:"title",text:Array.from(pack.title.slice(title.value.length)).slice(0,96).join("")}});
    } else if(checkpoint.done===checkpoint.expected) {
      return result(type,{...base,native_input:{disposition:"body_aligned"}});
    } else {
      const anchor=checkpoint.rows.at(-1)||editor;
      if (!focusRow(anchor))
        return result(type,{...base,native_input:{disposition:"focus_unconfirmed"}});
      const separator=checkpoint.done>0&&!checkpoint.tail&&!checkpointSummary.empty_tail;
      const literal=pack.blocks[checkpoint.done].text.match(/^(?:\d+\.|>|#{1,6}|[-*+]) /);
      if(literal && checkpoint.tail.length>0 && checkpoint.tail.length<literal[0].length)
        return result(type,{...base,native_input:{disposition:"literal_prefix_unconfirmed"}});
      return result(type,{...base,native_input:{disposition:"ready",target:"body",separator,
        literal:checkpoint.tail.length===0&&literal?literal[0].slice(0,-1):null,
        text:Array.from(pack.blocks[checkpoint.done].text.slice(checkpoint.tail.length||
          (literal?literal[0].length:0))).slice(0,96).join("")}});
    }
    return result(type,{...base,native_input:{disposition:"focus_unconfirmed"}});
  }
  if (["text","cover","crop"].includes(expected.edit_action) && !accountReady) {
    method="not_dispatched";
  } else if (expected.edit_action === "text") {
    if (textMatches) method = "already_matches";
    else if (!title || !editor || type !== "empty_draft" || typeof title.value !== "string" ||
      title.readOnly || title.disabled || found(document,'[role="dialog"]').length) method = "not_dispatched";
    else {
      const fragment = document.createElement("div");
      let list;
      const append=(node,block)=>{
        let offset=0;
        for(const mark of block.marks||[]) {
          node.append(document.createTextNode(block.text.slice(offset,mark.start)));
          const part=document.createElement(mark.kind==="link"?"a":mark.kind);
          if(mark.kind==="link")part.setAttribute("href",mark.href);
          part.textContent=block.text.slice(mark.start,mark.end);
          node.append(part);offset=mark.end;
        }
        node.append(document.createTextNode(block.text.slice(offset)));
      };
      for (const block of pack.blocks) {
        if (block.kind === "ol" || block.kind === "ul") {
          if (list?.localName !== block.kind) {
            list = document.createElement(block.kind);
            fragment.append(list);
          }
          const item=document.createElement("li");
          append(item,block);
          list.append(item);
        } else {
          list=null;
          const node=document.createElement(block.kind);
          if(block.kind!=="hr") append(node,block);
          fragment.append(node);
        }
      }
      const transfer = new DataTransfer();
      transfer.setData("text/html",fragment.innerHTML);
      transfer.setData("text/plain",pack.blocks.map(row=>row.text).join("\n\n"));
      editor.focus({preventScroll:true});
      const range = document.createRange();
      range.selectNodeContents(editor);
      range.collapse(true);
      const selection = document.getSelection();
      selection.removeAllRanges();
      selection.addRange(range);
      const paste=new ClipboardEvent("paste",{clipboardData:transfer,bubbles:true,cancelable:true,composed:true});
      if (paste.clipboardData?.getData("text/html")!==fragment.innerHTML) {
        Object.defineProperty(paste,"clipboardData",{value:transfer});
      }
      const acceptedByListener=!editor.dispatchEvent(paste);
      const bodyVisible=!!editor.innerText.trim();
      operationDetail={paste_sent:true,paste_default_prevented:acceptedByListener,
        body_visible_after_paste:bodyVisible,title_input_sent:false};
      if (acceptedByListener || bodyVisible) {
        const setter = Object.getOwnPropertyDescriptor(
          title instanceof HTMLTextAreaElement ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype,"value").set;
        setter.call(title,pack.title);
        title.dispatchEvent(new InputEvent("input",{bubbles:true,inputType:"insertText",data:pack.title}));
        operationDetail.title_input_sent=true;
      }
      method = "dispatched";
    }
  } else if (["cover","cover_field"].includes(expected.edit_action)) {
    const add = coverButtons.length===1?coverButtons[0]:null;
    const inputs=expected.fixture?cover?.querySelectorAll('input[type=file][accept*="image"]'):
      add?.parentElement?.querySelectorAll('input[type=file][data-testid="fileInput"][accept*="image"]');
    const target=inputs?.length===1?inputs[0]:null;
    if(expected.edit_action==="cover_field") return platformAccount==="@example_workbench_account" &&
      textMatches && !knownCover && (cover || knownEmptyCover) && !stableCovers.length &&
      target && !target.disabled && !target.multiple && !target.files.length &&
      !found(document,'[role="dialog"]').length ? target : null;
    if (!textMatches || coverVisible || !(cover || knownEmptyCover) || !target || target.disabled || target.multiple ||
      !pack.cover?.data || found(document,'[role="dialog"]').length) method = "not_dispatched";
    else {
      const ext={"image/webp":"webp","image/png":"png","image/jpeg":"jpg"}[pack.cover.mime];
      const bytes=Uint8Array.from(atob(pack.cover.data),chr=>chr.charCodeAt(0));
      const transfer=new DataTransfer();
      transfer.items.add(new File([bytes],"cover-"+pack.cover.id+"."+ext,{type:pack.cover.mime}));
      target.files=transfer.files;
      target.dispatchEvent(new Event("input",{bubbles:true}));
      target.dispatchEvent(new Event("change",{bubbles:true}));
      method="dispatched";
    }
  } else if (expected.edit_action === "crop") {
    const dialog=single(document,'[role="dialog"]');
    const apply=dialog&&single(dialog,'button[data-testid="applyButton"]');
    const image=dialog&&single(dialog,'img');
    if (textMatches && apply && !apply.disabled && /^(应用|Apply)$/.test((apply.innerText||apply.getAttribute("aria-label")||"").trim()) &&
      image?.complete && image.naturalWidth && /^(blob:|data:image\/)/.test(image.src)) {
      apply.click();
      method="dispatched";
    } else method="not_dispatched";
  }
  const capped = draftTitle?.length > 1000 || pieces?.length > 100 || pieces?.some(text => text.length > 2000);
  const dialog=single(document,'[role="dialog"]');
  const cropImage=dialog&&single(dialog,"img");
  return result(type, {
    object_matched: true, draft_id: expected.draft, title: draftTitle?.slice(0, 1000) ?? null,
    paragraphs: pieces?.slice(0, 100).map(text => text.slice(0, 2000)) ?? null,
    cover: coverVisible ? "visible" : !knownCover && !stableCovers.length && (cover || knownEmptyCover) ? "not_visible" : null,
    cover_persisted:!!coverVisible && !!persistedCover(knownCover),
    cover_media_id:coverVisible?(expected.fixture?fixtureImageId(knownCover):persistedCover(knownCover)):null,
    cover_crop_loaded:!!cropImage?.naturalWidth&&!!single(dialog,'button[data-testid="applyButton"]'),
    truncated: !!capped,
    operation: method,
    operation_detail:operationDetail,
    editor_readback:editorReadback,
    native_input_route:nativeRoute,
    text_checkpoint:checkpointSummary,
    title_matches:titleMatches,
    body_structure_matches:bodyStructureMatches,
    inline_images:actualInline,
    inline_prefix_matches:inlinePrefix,
    inline_matches:inlineComplete,
    first_format_mismatch:checkpoint && checkpoint.done===checkpoint.expected && pack ?
      structure.findIndex((b,i)=>b.kind!==pack.blocks[i].kind):null,
    text_matches: pack ? textMatches : undefined,
  });
})
