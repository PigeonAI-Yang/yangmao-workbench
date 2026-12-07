import React, {useEffect, useLayoutEffect, useRef, useState} from "react";

/*
 * PageFit · 工作台「页面不内部滚动、内容分页」的通用机制（第三版）。
 *
 * 关键事实：CSS transform 不影响布局，offsetTop/offsetHeight 永远反映自然排布——
 * 所以不需要「先撤位移再测量」的状态机。每次 React 渲染后在 layout effect 直接量，
 * 计算结果有变化才 setState（逐项比较），数据稳定后自然停，不存在测量环。
 *
 * 分页规则（站主：不滚动、只翻页、分页不能藏掉操作按钮）：
 * - 小块不拆：块底越过本屏末尾时整块移到下一屏开头；
 * - 超高块自然跨屏：上一屏末尾露出的部分，下一屏开头继续；
 * - 内容沿纵轴 translate 平移，任何按钮都能翻到，不会被永久裁掉。
 */
function sameWindows(a: number[], b: number[]): boolean {
  if (a.length !== b.length) return false;
  for (let i = 0; i < a.length; i++) if (Math.abs(a[i] - b[i]) > 1) return false;
  return true;
}

export function PageFit({children, resetKey}: {children: React.ReactNode; resetKey: string}) {
  const viewRef = useRef<HTMLDivElement>(null);
  const stripRef = useRef<HTMLDivElement>(null);
  const [starts, setStarts] = useState<number[]>([0]);
  const [page, setPage] = useState(0);
  const [, setBump] = useState(0);

  const items = React.Children.toArray(children);

  // 每次渲染后测量。offsetTop 不受 strip 自身 transform 影响，量到的始终是自然布局。
  useLayoutEffect(() => {
    const view = viewRef.current;
    const strip = stripRef.current;
    if (!view || !strip) return;
    const kids = Array.from(strip.children) as HTMLElement[];
    const vh = view.clientHeight;
    if (!vh || kids.length === 0) {
      setStarts(prev => (prev.length === 1 && prev[0] === 0 ? prev : [0]));
      return;
    }
    const offs = kids.map(k => ({top: k.offsetTop, bottom: k.offsetTop + k.offsetHeight}));
    const total = offs[offs.length - 1].bottom;
    const ws: number[] = [0];
    let cur = 0;
    for (let guard = 0; guard < 400; guard++) {
      const end = cur + vh;
      if (total <= end + 2) break;
      // 优先在块边界换屏：找第一个底部越过本屏末尾的块。
      let nb = -1;
      for (let i = 0; i < offs.length; i++) {
        if (offs[i].bottom > end + 2) { nb = i; break; }
      }
      let next: number;
      if (nb >= 0 && offs[nb].top > cur && offs[nb].top < end) {
        // 小块在本屏内开始却放不下：整块挪到下一屏开头。
        next = offs[nb].top;
      } else {
        // 超高块跨屏或没有更优边界：按整屏步进，跨屏块上下两屏自然衔接。
        next = end;
      }
      if (next <= cur) next = end;
      if (next >= total - 2) break;
      ws.push(next);
      cur = next;
    }
    setStarts(prev => (sameWindows(prev, ws) ? prev : ws));
    setPage(prev => Math.min(prev, ws.length - 1));
  });

  // 强制重测的两类时机：
  // 1) 视口尺寸变化（窗口缩放等）；
  // 2) strip 内 DOM/文本/关键属性变化——队列面板这类子组件自行拉数据重渲染，
  //    父级与 PageFit 都不会跟着渲染，不观察就会永远按空内容量一次。
  //    transform 不参与布局，测量幂等（结果相同不 setState），不会成环。
  useEffect(() => {
    const view = viewRef.current;
    const strip = stripRef.current;
    if (!view || !strip) return;
    const bump = () => setBump(v => v + 1);
    const ro = new ResizeObserver(bump);
    ro.observe(view);
    const mo = new MutationObserver(bump);
    mo.observe(strip, {childList: true, subtree: true, characterData: true, attributes: true,
      attributeFilter: ["hidden", "colspan", "src", "href"]});
    return () => {ro.disconnect(); mo.disconnect()};
  }, []);

  // 切页面/业务日回到第一屏。
  useEffect(() => {
    setPage(0);
  }, [resetKey]);

  const count = starts.length;
  const pg = Math.min(page, count - 1);
  const ty = starts[pg] || 0;

  return (
    <div className="pagefit-wrap">
      <div className="pagefit" ref={viewRef}>
        <div
          className="pagefit-strip"
          ref={stripRef}
          style={{transform: `translateY(${-ty}px)`}}
        >
          {items.map((child, i) => (
            <div key={i} className="pagefit-block">{child}</div>
          ))}
        </div>
      </div>
      {count > 1 ? (
        <nav className="pagefit-nav" aria-label="分页">
          <button type="button" disabled={pg <= 0} onClick={() => setPage(p => Math.max(0, p - 1))}>上一页</button>
          <span className="pagefit-pos">{pg + 1} / {count}</span>
          <button type="button" disabled={pg >= count - 1} onClick={() => setPage(p => Math.min(count - 1, p + 1))}>下一页</button>
        </nav>
      ) : null}
    </div>
  );
}
