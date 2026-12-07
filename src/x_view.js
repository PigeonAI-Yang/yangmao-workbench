(() => {
  const visible = node => !!node?.getClientRects().length &&
    getComputedStyle(node).visibility === "visible";
  const account = visible(document.querySelector('[data-testid="SideNav_AccountSwitcher_Button"]'));
  const articles = [...document.querySelectorAll('article[data-testid="tweet"]')].filter(visible);
  const rows = articles.map(article => {
    const candidates = [...article.querySelectorAll("a[href*='/status/'] time[datetime]")];
    const time = candidates.find(node => !node.closest('[data-testid="quoteTweet"]'));
    const link = time?.closest("a");
    const match = link && new URL(link.href).pathname.match(/^\/([a-zA-Z0-9_]{1,15})\/status\/(\d+)$/);
    if (!match || !time.dateTime || new URL(link.href).origin !== location.origin) return null;
    const body = article.querySelector('[data-testid="tweetText"]');
    return {
      status_id: match[2],
      author: match[1],
      url: `https://x.com/${match[1]}/status/${match[2]}`,
      posted_at_raw: time.dateTime,
      timeline_kind: article.querySelector('[data-testid="socialContext"],[data-testid="placementTracking"]') ? "context" : "original",
      text: body?.innerText || "",
      images: [...article.querySelectorAll('[data-testid="tweetPhoto"] img')]
        .map(img => img.currentSrc || img.src).filter(src => src.startsWith("https://pbs.twimg.com/media/")),
    };
  });
  const challenge = [...document.querySelectorAll(
    '[data-testid*="captcha" i],iframe[src*="arkoselabs" i],iframe[src*="captcha" i],iframe[title*="challenge" i]'
  )].some(visible);
  const dialogs = [...document.querySelectorAll('[role="dialog"],[aria-modal="true"]')].some(visible);
  let shell = document.body?.innerText || "";
  if (account && !dialogs) {
    for (let i=0; i<articles.length; i++) {
      const body = articles[i].querySelector('[data-testid="tweetText"]');
      if (rows[i] && visible(body) && body.innerText) shell = shell.replace(body.innerText, "");
    }
  }
  const viewport = document.scrollingElement;
  const nav = performance.getEntriesByType("navigation")[0];
  return {
    url: location.href, epoch: performance.timeOrigin,
    navigation: nav ? {url:nav.name, type:nav.type, response_status:nav.responseStatus ?? null} : null,
    ready: document.readyState,
    y: window.scrollY, viewport: innerHeight, height: viewport?.scrollHeight || 0,
    account, challenge, dialogs, shell: shell.slice(0, 40000), rows,
  };
})()
