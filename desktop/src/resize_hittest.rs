//! 无边框窗口的边缘缩放：对齐 tauri 官方的 undecorated_resizing 设计。
//!
//! 机制说明（为什么是它而不是别的）：
//!
//! 1. 有阴影（shadow(true)）的无边框窗口在客户区外有一圈非客户区垫层
//!    （tao 在 WM_NCCALCSIZE 里内缩 8/1/8/8 产生）。这层垫层就是 Windows
//!    的可缩放边框：鼠标落在上面时系统边框命中直接提供左/右/底三边和
//!    四个角的原生缩放，光标、拖拽反馈与原生窗口完全一致。垫层在 DWM
//!    合成下带一点玻璃质感，这是 Windows 无边框窗口的标准外观。
//!
//! 2. 顶边垫层只有 1px，几乎不可命中，所以官方做法是在客户区内叠一个
//!    镂空的透明子窗：用 SetWindowRgn 把中间掏空，只留下顶边一条环带。
//!    命中落在环带上时子窗把 WM_NCLBUTTONDOWN 连同 HTTOP 转发给父窗口，
//!    进入原生缩放模态。最大化时环带移除（最大化本就不允许缩放）。
//!
//! 3. 曾经尝试过两条别的路，都有明确的否决证据，记录在此避免重走：
//!    - 取消垫层（WM_NCCALCSIZE 原样放行）：垫层消失的同时隐形缩放边框
//!      也消失，而且 WebView2 的 Chrome_WidgetWin_1 对所有命中都直接应答
//!      HTCLIENT，HTTRANSPARENT 上抛链在 Chromium 窗口树里根本走不通，
//!      所有边缘缩放全部失效。
//!    - 把 webview 负坐标延伸进垫层区：子窗口进入非客户区后遮盖系统
//!      边框命中，缩放失效，且垫层的玻璃合成照样压在内容上。
//!
//! 窗口尺寸/DPI 变化时用 update_resize_edges 同步环带几何。

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{CombineRgn, CreateRectRgn, DeleteObject, RGN_DIFF, SetWindowRgn};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, FindWindowExW, GetClientRect, GetParent, GetWindowPlacement,
    IsZoomed, PostMessageW, RegisterClassExW, SetWindowPos, SWP_ASYNCWINDOWPOS, SWP_NOACTIVATE,
    SWP_NOMOVE, SWP_NOOWNERZORDER, SWP_NOSIZE, SWP_SHOWWINDOW, SW_MAXIMIZE, HTTOP,
    SM_CYFRAME, WINDOWPLACEMENT, WINDOW_EX_STYLE, WM_NCHITTEST, WM_NCLBUTTONDOWN, WNDCLASSEXW,
    WNDCLASS_STYLES, WS_CHILD, WS_CLIPSIBLINGS, WS_VISIBLE,
};

const CLASS_NAME: PCWSTR = w!("YmOpsTopResizeEdge");
const WINDOW_NAME: PCWSTR = w!("top resize edge");

/// 从鼠标消息的 lParam 还原带符号屏幕坐标（16 位截断后符号扩展）。
fn mouse_coords(lparam: LPARAM) -> (i32, i32) {
    let cx = (lparam.0 & 0xffff) as u16 as i16 as i32;
    let cy = ((lparam.0 >> 16) & 0xffff) as u16 as i16 as i32;
    (cx, cy)
}

/// 命中只在顶边一条：整个子窗的可见区域就是顶边环带，
/// 所以 WM_NCHITTEST 到达这里必然意味着鼠标在顶边，直接命中 HTTOP。
/// 最大化时不介入（交给默认，缩放本就被禁止）。
unsafe fn hit_top(hwnd: HWND, lparam: LPARAM) -> bool {
    if let Ok(parent) = GetParent(hwnd) {
        if IsZoomed(parent).as_bool() {
            return false;
        }
    }
    // 命中测试本身说明鼠标在子窗的环带区域内（其余区域被镂空），
    // 但鼠标也可能在环带之外、经父窗转发不到这里，这里收到的就一定是环带命中。
    let _ = mouse_coords(lparam);
    true
}

unsafe extern "system" fn edge_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_NCHITTEST => {
            if hit_top(hwnd, lparam) {
                return LRESULT(HTTOP as isize);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_NCLBUTTONDOWN => {
            if hit_top(hwnd, lparam) {
                if let Ok(parent) = GetParent(hwnd) {
                    let _ = PostMessageW(Some(parent), WM_NCLBUTTONDOWN, WPARAM(HTTOP as usize), lparam);
                    return LRESULT(0);
                }
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

/// 把子窗镂空，只留下顶边一条 DPI 边框高度的环带接收鼠标；
/// 其余区域点击和绘制都穿透到下层 webview，业务输入不受影响。
unsafe fn hollow_top_only(hwnd: HWND, width: i32, height: i32) {
    let dpi = GetDpiForWindow(hwnd);
    let border_y = GetSystemMetricsForDpi(SM_CYFRAME, dpi);

    let outer = CreateRectRgn(0, 0, width, height);
    let inner = CreateRectRgn(0, border_y, width, height);
    CombineRgn(Some(outer), Some(outer), Some(inner), RGN_DIFF);
    let _ = DeleteObject(inner.into());
    // SetWindowRgn 成功后系统接管 outer，不能再删
    if SetWindowRgn(hwnd, Some(outer), true) == 0 {
        let _ = DeleteObject(outer.into());
    }
}

/// 判断窗口是否最大化（用 placement，与 tauri 官方一致）。
fn is_maximized(window: HWND) -> bool {
    let mut placement = WINDOWPLACEMENT {
        length: core::mem::size_of::<WINDOWPLACEMENT>() as u32,
        ..WINDOWPLACEMENT::default()
    };
    unsafe { GetWindowPlacement(window, &mut placement) }.is_ok()
        && placement.showCmd == SW_MAXIMIZE.0 as u32
}

/// 在父窗口创建（幂等）覆盖全窗的顶边缩放热区子窗，返回子窗句柄值；失败返回 0。
pub fn attach_resize_edges(parent_hwnd: isize) -> isize {
    let parent = HWND(parent_hwnd as _);
    unsafe {
        if let Ok(existing) = FindWindowExW(Some(parent), None, CLASS_NAME, WINDOW_NAME) {
            return existing.0 as isize;
        }

        let class = WNDCLASSEXW {
            cbSize: core::mem::size_of::<WNDCLASSEXW>() as u32,
            style: WNDCLASS_STYLES::default(),
            lpfnWndProc: Some(edge_wndproc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: GetModuleHandleW(None).map(|h| HINSTANCE(h.0)).unwrap_or_default(),
            hIcon: Default::default(),
            hCursor: Default::default(),
            hbrBackground: Default::default(),
            lpszMenuName: PCWSTR::null(),
            lpszClassName: CLASS_NAME,
            hIconSm: Default::default(),
        };
        RegisterClassExW(&class);

        let mut rect = RECT::default();
        if GetClientRect(parent, &mut rect).is_err() {
            return 0;
        }
        let width = rect.right - rect.left;
        let height = rect.bottom - rect.top;

        let Ok(child) = CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            CLASS_NAME,
            WINDOW_NAME,
            WS_CHILD | WS_VISIBLE | WS_CLIPSIBLINGS,
            0,
            0,
            width,
            height,
            Some(parent),
            None,
            GetModuleHandleW(None).ok().map(|h| HINSTANCE(h.0)),
            None,
        ) else {
            return 0;
        };
        hollow_top_only(child, width, height);
        // 置顶到所有 webview 之上：顶边环带才能收到鼠标。
        // 其余区域是镂空的，点击和绘制都穿透，不影响业务页面。
        let _ = SetWindowPos(
            child,
            Some(windows::Win32::UI::WindowsAndMessaging::HWND_TOP),
            0,
            0,
            0,
            0,
            SWP_ASYNCWINDOWPOS | SWP_NOACTIVATE | SWP_NOOWNERZORDER | SWP_NOMOVE | SWP_NOSIZE,
        );
        child.0 as isize
    }
}

/// 窗口尺寸/DPI 变化后同步热区子窗并重建镂空区域。
/// 最大化时把子窗缩到零尺寸（最大化不允许缩放，环带不能吞掉顶边点击）。
pub fn update_resize_edges(child_hwnd: isize, parent_hwnd: isize) {
    if child_hwnd == 0 {
        return;
    }
    let child = HWND(child_hwnd as _);
    let parent = HWND(parent_hwnd as _);
    unsafe {
        if is_maximized(parent) {
            let _ = SetWindowPos(
                child,
                Some(windows::Win32::UI::WindowsAndMessaging::HWND_TOP),
                0,
                0,
                0,
                0,
                SWP_ASYNCWINDOWPOS | SWP_NOACTIVATE | SWP_NOOWNERZORDER | SWP_NOMOVE | SWP_SHOWWINDOW,
            );
            return;
        }
        let mut rect = RECT::default();
        if GetClientRect(parent, &mut rect).is_err() {
            return;
        }
        let width = rect.right - rect.left;
        let height = rect.bottom - rect.top;
        let _ = SetWindowPos(
            child,
            Some(windows::Win32::UI::WindowsAndMessaging::HWND_TOP),
            0,
            0,
            width,
            height,
            SWP_ASYNCWINDOWPOS | SWP_NOACTIVATE | SWP_NOOWNERZORDER | SWP_NOMOVE,
        );
        hollow_top_only(child, width, height);
    }
}