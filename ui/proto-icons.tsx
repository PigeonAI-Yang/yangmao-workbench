import React from "react";

/*
 * 原型图标库 · 从站主验收原型 social-overview-wireframe/boards/Main.html 提取。
 * 统一 24×24 viewBox、stroke=currentColor（平台彩色 logo 用 fill）。在 React 中以 <Ico name/> 复用，
 * 颜色由 CSS currentColor 控制，保证浅色的新视觉一致。小红书 red/微信 wx 等为品牌填充图形。
 */

const PATHS: Record<string, string> = {
  bars: '<path d="M4 20v-7h3v7zm7 0V4h3v16zm7 0V9h3v11z"/>',
  pen: '<path d="m4 16 11-11 4 4L8 20H4zM13 7l4 4"/>',
  box: '<path d="M3 12l4-7h10l4 7v7H3zM3 12h5l2 3h4l2-3h5"/>',
  check: '<rect x="4" y="4" width="16" height="16" rx="3"/><path d="m8 12 3 3 5-6"/>',
  calendar: '<rect x="3" y="6" width="18" height="15" rx="2"/><path d="M7 3v6m10-6v6M3 11h18"/>',
  tree: '<circle cx="12" cy="5" r="2"/><circle cx="5" cy="18" r="2"/><circle cx="19" cy="18" r="2"/><path d="M12 7v5m-7 4v-4h14v4"/>',
  layers: '<path d="m3 8 9-5 9 5-9 5zm0 5 9 5 9-5M3 18l9 5 9-5"/>',
  doc: '<rect x="5" y="3" width="14" height="18" rx="2"/><path d="M8 9h8m-8 4h8m-8 4h5"/>',
  users: '<circle cx="9" cy="8" r="3"/><path d="M3 20v-2a4 4 0 0 1 4-4h4a4 4 0 0 1 4 4v2zm13-15a3 3 0 0 1 0 6m2 3a4 4 0 0 1 3 4v2h-3"/>',
  eye: '<path d="M2 12s4-7 10-7 10 7 10 7-4 7-10 7S2 12 2 12z"/><circle cx="12" cy="12" r="3"/>',
  heart: '<path d="M12 21 4 13C-2 6 6 1 12 7c6-6 14-1 8 6z"/>',
  play: '<circle cx="12" cy="12" r="9"/><path d="m10 8 6 4-6 4z"/>',
  next: '<path d="m9 6 6 6-6 6"/>',
  external: '<path d="M13 4h7v7m0-7-9 9m7 0v7H4V6h7"/>',
  plus: '<path d="M12 5v14M5 12h14"/>',
  back: '<path d="m15 6-6 6 6 6"/>',
  search: '<circle cx="11" cy="11" r="7"/><path d="m20 20-3.5-3.5"/>',
  gear: '<circle cx="12" cy="12" r="3"/><path d="M12 2v3m0 14v3M2 12h3m14 0h3M5 5l2 2m10 10 2 2M19 5l-2 2M7 17l-2 2"/>',
  // 平台品牌 logo
  x: '<path fill="currentColor" stroke="none" d="M3 3h5l5 7 6-7h2l-7 8 7 10h-5l-5-7-6 7H3l7-8zm3 2 11 14h1L7 5z"/>',
  bili: '<rect x="3" y="7" width="18" height="14" rx="3"/><path d="m7 3 4 4m6-4-4 4M7 13l3-1m4 0 3 1m-7 4q2 2 4 0"/>',
  yt: '<rect x="1" y="5" width="22" height="15" rx="4" fill="currentColor" stroke="none"/><path fill="white" stroke="none" d="m10 9 6 3.5-6 3.5z"/>',
  wxv: '<path d="M12 13C-5-9 2 26 10 18l8-12c9-10 2 22-5 11z"/>',
  dou: '<path stroke-width="3.6" d="M13 17a4 4 0 1 1-4-4h1m3 4V4h2c0 3 2 5 5 5"/>',
  red: '<rect x="0" y="4" width="24" height="16" rx="5" fill="currentColor" stroke="none"/><text x="12" y="15" text-anchor="middle" fill="white" stroke="none" font-size="7" font-weight="bold">小红书</text>',
  wx: '<path fill="currentColor" stroke="none" d="M11 3C5 3 1 6 1 10c0 2 1 4 3 5l-1 3 4-2c1 1 3 1 4 1-1-2 0-7 7-8-1-3-4-6-7-6zm7 7c-4 0-7 3-7 6s3 6 7 6l3-1 2 1-1-3c3-4 1-9-4-9z"/><path stroke="white" d="M7 8h.01m6 0h.01m3 7h.01m4 0h.01"/>',
};

export type IconName = keyof typeof PATHS;

/*
 * 品牌羊头标准标志：逐字来自 identity-v1/logos/symbol.svg（站长验收的现行 VI），
 * 含三道黄色光芒，不做重绘或简化。侧栏等品牌位统一用它，不再使用原型的手绘羊。
 * viewBox 是标志的原始横构图 136×94，按宽高等比缩放。
 */
const BRAND_MARK =
  '<path d="M20 40C17 36 20 31 27 30C24 23 32 17 40 18C44 18 48 20 50 23C53 15 60 12 67 14C73 16 77 20 77 25C82 22 90 23 93 30C95 34 93 38 91 40C102 42 108 48 106 55C104 62 97 65 90 61C94 69 90 78 80 82C68 88 43 89 36 78C26 81 19 74 20 67C21 63 24 59 27 56C20 63 11 63 7 57C2 49 9 42 20 40Z" fill="#FFFFFF" stroke="#1D1C1A" stroke-width="4.7"/>' +
  '<path d="M35 46C40 51 48 48 52 42C56 49 64 51 70 43C74 49 80 49 84 44M90 61L85 55M57 68q5 6 11-.4" fill="none" stroke="#1D1C1A" stroke-width="4.4"/>' +
  '<circle cx="49" cy="59" r="3.1" fill="#1D1C1A"/>' +
  '<circle cx="73" cy="57.6" r="3.1" fill="#1D1C1A"/>' +
  '<path d="M102 23l5-14M111 30l12-11M113 40l16-4" fill="none" stroke="#FFD43B" stroke-width="6.5"/>';

export function BrandMark({size = 40, className = ""}: {size?: number; className?: string}) {
  const height = Math.round((size * 94) / 136);
  return (
    <svg
      className={className}
      role="img"
      aria-label="羊毛团"
      viewBox="0 0 136 94"
      width={size}
      height={height}
      dangerouslySetInnerHTML={{__html: BRAND_MARK}}
    />
  );
}

/*
 * 方形应用图标（黄底无外圈）：对应站主 2026-11-30 确认的成品图
 * codex-clipboard-b2e4c8a1（黄底 #FFD43B 满铺、羊头居中偏大、三道墨色光芒、无白色外圈）。
 * 羊头与光芒取自标准标志 symbol.svg 的原路径，按站主定稿改墨色光芒，等比缩放进方形画布，
 * 与 VI 无关的自由发挥一概不做。侧栏、favicon、壳页面统一用它。
 */
/*
 * 羊头+光芒整体取自 symbol.svg 原始坐标系（136×94），先等比缩放 0.57 再平移进
 * 100×100 方形画布：含光芒总宽约 80、总高约 58，居中略偏上。光芒按站主定稿改墨色。
 */
const ICON_MARK =
  '<g transform="translate(10.5 17.5) scale(0.62)">' +
  '<path d="M20 40C17 36 20 31 27 30C24 23 32 17 40 18C44 18 48 20 50 23C53 15 60 12 67 14C73 16 77 20 77 25C82 22 90 23 93 30C95 34 93 38 91 40C102 42 108 48 106 55C104 62 97 65 90 61C94 69 90 78 80 82C68 88 43 89 36 78C26 81 19 74 20 67C21 63 24 59 27 56C20 63 11 63 7 57C2 49 9 42 20 40Z" fill="#FFFFFF" stroke="#1D1C1A" stroke-width="4.7"/>' +
  '<path d="M35 46C40 51 48 48 52 42C56 49 64 51 70 43C74 49 80 49 84 44M90 61L85 55M57 68q5 6 11-.4" fill="none" stroke="#1D1C1A" stroke-width="4.4"/>' +
  '<circle cx="49" cy="59" r="3.1" fill="#1D1C1A"/>' +
  '<circle cx="73" cy="57.6" r="3.1" fill="#1D1C1A"/>' +
  '<path d="M102 23l5-14M111 30l12-11M113 40l16-4" fill="none" stroke="#1D1C1A" stroke-width="6.5"/>' +
  '</g>';

export function BrandIcon({size = 40, className = "", rounded = true}: {
  size?: number;
  className?: string;
  rounded?: boolean;
}) {
  const rx = rounded ? Math.round(size * 0.24) : 0;
  return (
    <svg
      className={className}
      role="img"
      aria-label="羊毛团"
      viewBox="0 0 100 100"
      width={size}
      height={size}
      dangerouslySetInnerHTML={{
        __html:
          `<rect width="100" height="100" rx="${rx}" fill="#FFD43B"/>` +
          ICON_MARK,
      }}
    />
  );
}

/* 与 BrandIcon 完全相同的图形，供 favicon 内嵌（data-URI）等纯 SVG 场景复用。 */
export function brandIconSvg(size = 64): string {
  const rx = Math.round(size * 0.24);
  return (
    `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100" width="${size}" height="${size}">` +
    `<rect width="100" height="100" rx="${rx}" fill="#FFD43B"/>` +
    ICON_MARK +
    `</svg>`
  );
}

export function Ico({name, size = 22, className = "", color}: {
  name: string;
  size?: number;
  className?: string;
  color?: string;
}) {
  const body = PATHS[name] || PATHS.doc;
  return (
    <svg
      className={`ico ${className}`}
      aria-hidden="true"
      viewBox="0 0 24 24"
      width={size}
      height={size}
      fill="none"
      stroke="currentColor"
      strokeWidth={1.65}
      strokeLinecap="round"
      strokeLinejoin="round"
      style={color ? {color} : undefined}
      dangerouslySetInnerHTML={{__html: body}}
    />
  );
}

/* 平台品牌色（浅色底上的图标颜色），与原型一致。 */
export const PLATFORM_META: Record<string, {label: string; icon: string; color: string}> = {
  x: {label: "X", icon: "x", color: "#171717"},
  bilibili: {label: "B站", icon: "bili", color: "#0e9fd8"},
  youtube: {label: "YouTube", icon: "yt", color: "#e43137"},
  "wechat-video": {label: "视频号", icon: "wxv", color: "#f08519"},
  douyin: {label: "抖音", icon: "dou", color: "#171717"},
  xiaohongshu: {label: "小红书", icon: "red", color: "#e43137"},
  "wechat-mp": {label: "微信公众号", icon: "wx", color: "#20bf53"},
};
