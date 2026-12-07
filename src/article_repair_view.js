(function (wanted) {
  const visible = el => el && el.getClientRects().length &&
    !el.closest('[hidden],[aria-hidden=true]') && getComputedStyle(el).visibility === 'visible';
  const root = [...document.querySelectorAll('main[data-repair-surface]')].filter(visible);
  if (location.href !== wanted.url || root.length !== 1 ||
      root[0].dataset.repairSurface !== wanted.surface ||
      root[0].dataset.post !== wanted.post || root[0].dataset.draft !== wanted.draft ||
      root[0].dataset.author !== '@example_workbench_account') return JSON.stringify(null);
  const doc = root[0];
  function one(selector) {
    const elements = [...doc.querySelectorAll(selector)].filter(visible);
    return elements.length === 1 ? elements[0] : null;
  }
  const state = doc.dataset.state;
  if (state === 'withdrawn' && wanted.surface === 'public' && !wanted.action) {
    return JSON.stringify({state});
  }
  const heading = one('[data-repair-title]');
  const body = one('[data-repair-body]');
  const cover = one('img[data-repair-cover]');
  if (!heading || !body || !cover || !cover.complete || !cover.naturalWidth) return JSON.stringify(null);
  const blocks = [];
  const images = [];
  const norm = el => el.textContent.replace(/[\u00a0\u202f]/g,' ').trim();
  for (const node of body.children) {
    let tag = node.localName;
    if (tag === 'figure') {
      const img = node.querySelectorAll('img');
      if (img.length !== 1 || !visible(img[0]) || !img[0].complete || !img[0].naturalWidth ||
          !/^[a-f0-9]{64}$/.test(img[0].dataset.repairMedia || '') ||
          Number(node.dataset.repairPosition) !== images.length+1) return JSON.stringify(null);
      images.push({id:img[0].dataset.repairMedia,after:blocks.length});
      continue;
    }
    let rows = node.matches('ul,ol') ? [...node.children] : [node];
    if (!['ul','ol','p','h2','h3','hr'].includes(tag) ||
        (node.matches('ul,ol') && !rows.every(el=>el.matches('li')))) return JSON.stringify(null);
    for (const el of rows) {
      if (!visible(el)) return JSON.stringify(null);
      blocks.push({kind:tag,text:norm(el),markup:el.innerHTML});
    }
  }
  const evidence = {state,title:norm(heading),cover:cover.dataset.repairCover,images,blocks};
  if (!wanted.action) return JSON.stringify(evidence);
  // Re-check the full snapshot in the same evaluation as the only click or file selection.
  function signature(value) {
    if (Array.isArray(value)) return value.map(signature);
    if (!value || typeof value !== 'object') return value;
    return Object.fromEntries(Object.keys(value).sort().map(key => [key, signature(value[key])]));
  }
  if (JSON.stringify(signature(evidence))!==JSON.stringify(signature(wanted.expected))) return JSON.stringify(null);
  if (wanted.action === 'replace') {
    const input = one('input[type=file][data-repair-replace="'+wanted.slot+'"]');
    return wanted.surface==='draft' && state==='draft' && input && !input.disabled ? input : JSON.stringify(null);
  }
  const control = one('button[data-repair-action="'+wanted.action+'"]');
  if (!control || control.disabled) return JSON.stringify(null);
  if ((wanted.action==='withdraw' && wanted.surface==='public' && state==='published') ||
      (wanted.action==='republish' && wanted.surface==='draft' && state==='draft')) {
    control.click();
    return JSON.stringify({dispatched:wanted.action});
  }
  return JSON.stringify(null);
})
