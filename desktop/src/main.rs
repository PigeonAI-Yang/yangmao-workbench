#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod resize_hittest;
mod installed;

use tauri::webview::NewWindowResponse;
use tauri::{
    Manager, PhysicalPosition, PhysicalSize, Url, WebviewUrl, WindowBuilder,
    WindowEvent, WebviewBuilder,
};


/// 顶栏高度（CSS 像素）。窗口正文 webview 的几何位置从这里排，
/// 顶栏永远不覆盖正文内容——不是靠页面里的占位补偿，而是两个 webview 分区。
const TITLEBAR_CSS_PX: u32 = 36;

/// 顶边缩放热区子窗句柄。窗口和 webview 事件都在主线程发生，
/// 静态原子只是为了让事件闭包与 setup 共享，不涉及跨线程数据竞争。
static RESIZE_EDGE_HWND: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);

/// 受管窗口内允许加载的页面：本机工作台和 Tauri 自带的壳页面。
fn is_internal(url: &Url) -> bool {
    match url.scheme() {
        "about" => true,
        "tauri" => true,
        "http" | "https" => match url.host_str() {
            Some("tauri.localhost") | Some("devtauri.localhost") => true,
            Some("127.0.0.1") | Some("[::1]") => url.port_or_known_default() == Some(8877),
            _ => false,
        },
        _ => false,
    }
}

/// 外链交给系统默认浏览器，不在受管窗口里打开。
fn open_in_system_browser(url: &Url) {
    let target = url.to_string();
    std::thread::spawn(move || {
        let _ = std::process::Command::new("rundll32")
            .args(["url.dll,FileProtocolHandler", &target])
            .spawn();
    });
}

/// 按当前窗口物理尺寸重排两个 webview：顶栏占顶部，正文占其余全部。
/// 窗口缩放（含最大化、拖到屏幕边缘贴靠）都会走这里，正文永远不会被顶栏压住。
fn layout_shell(window: &tauri::Window) {
    let size = match window.inner_size() {
        Ok(s) => s,
        Err(_) => return,
    };
    if size.width == 0 || size.height == 0 {
        return;
    }
    if let Some(view) = window.get_webview("next-frame") {
        let _ = view.set_size(size);
        if let Ok(parent) = window.hwnd() {
            resize_hittest::update_resize_edges(
                RESIZE_EDGE_HWND.load(std::sync::atomic::Ordering::Relaxed), parent.0 as isize);
        }
        return;
    }
    let scale = window.scale_factor().unwrap_or(1.0);
    let bar_h = ((TITLEBAR_CSS_PX as f64) * scale).round() as u32;
    if let Some(bar) = window.get_webview("titlebar") {
        let _ = bar.set_size(PhysicalSize::new(size.width, bar_h.min(size.height)));
        let _ = bar.set_position(PhysicalPosition::new(0i32, 0i32));
    }
    if let Some(content) = window.get_webview("content") {
        let rest = size.height.saturating_sub(bar_h);
        let _ = content.set_size(PhysicalSize::new(size.width, rest));
        let _ = content.set_position(PhysicalPosition::new(0i32, bar_h as i32));
    }

    // 顶边缩放热区子窗跟随窗口尺寸重排并重建镂空区域；
    // 最大化时它缩到零尺寸，不吞掉顶边的页面点击。
    if let Ok(parent) = window.hwnd() {
        let edge = RESIZE_EDGE_HWND.load(std::sync::atomic::Ordering::Relaxed);
        resize_hittest::update_resize_edges(edge, parent.0 as isize);
    }

}

/// 同步顶栏的最大化 / 还原图标与服务在线状态。
fn sync_titlebar(window: &tauri::Window) {
    if let Some(bar) = window.get_webview("titlebar").or_else(||window.get_webview("next-frame")) {
        let maximized = window.is_maximized().unwrap_or(false);
        let _ = bar.eval(format!(
            "window.__ymShellMax&&window.__ymShellMax({})",
            if maximized { "true" } else { "false" }
        ));
    }
}

fn main() {
    let mut installed=if !cfg!(debug_assertions) || std::env::args().any(|arg|arg=="--installed") {
        match installed::redirect() {
            Ok(true) => return,
            Ok(false) => (),
            Err(e) => installed::message(&e),
        }
        match installed::Host::start(){
            Ok(host)=>Some(host),
            Err(e)=>{installed::message(e.as_ref());return;}
        }
    }else{None};
    let next = (cfg!(feature = "workbench-next") && !std::env::args().any(|arg| arg == "--legacy"))
        || std::env::args().any(|arg| arg == "--next");
    let dev_next = installed.is_none() && cfg!(debug_assertions) && (std::env::args().any(|arg| arg == "--next-dev")
        || (cfg!(feature = "workbench-next") && !std::env::args().any(|arg| arg == "--next" || arg == "--legacy")));
    let next = next || dev_next || installed.is_some();
    let port = if let Some(host)=&installed {host.port} else if dev_next {
        std::env::var("YANGMAO_NEXT_DEV_PORT").ok().and_then(|s| s.parse::<u16>().ok()).filter(|p| *p >= 1024).unwrap_or(5184)
    } else { 8877 };
    // 仅开发构建开启 WebView2 远程调试，用来排查顶栏/正文页面的真实报错。
    // 9223 是本机环回端口，release 构建不包含这个行为。
    #[cfg(debug_assertions)]
    if installed.is_none() { std::env::set_var(
        "WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS",
        if next { "--remote-debugging-port=9224" } else { "--remote-debugging-port=9223" },
    ); }

    let updates=installed.as_mut().and_then(|host|host.updates.take());
    tauri::Builder::default()
        .setup(move |app| {
            // 裸窗口：无原生标题栏。顶栏是独立的本地 webview，
            // 拖拽、最小化、最大化、关闭全部在受信任的本地页面里发内核窗口命令。
            let window = WindowBuilder::new(app, "main")
                .title("羊毛团 · 运营工作台")
                .decorations(false)
                // 阴影模式不只是好看：tao 用它在 WM_NCCALCSIZE 里补偿无边框
                // 窗口最大化时的屏幕外溢，最大化后内容正好贴住工作区。
                // 四边缩放由我们自己的镂空热区子窗提供，不依赖 tao 的顶边命中。
                .shadow(true)
                .transparent(false)
                .visible(false)
                .inner_size(1440.0, 900.0)
                .center()
                .build()?;

            let initial = window.inner_size()?;
            if next {
                use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND};
                let hwnd = window.hwnd()?;
                let preference = DWMWCP_ROUND;
                unsafe { DwmSetWindowAttribute(
                    windows::Win32::Foundation::HWND(hwnd.0), DWMWA_WINDOW_CORNER_PREFERENCE,
                    &preference as *const _ as *const std::ffi::c_void, std::mem::size_of_val(&preference) as u32
                ) }?;
                window.add_child(
                    WebviewBuilder::new("next-frame",WebviewUrl::App(format!("next.html?port={port}").into()))
                        .on_navigation(move |url| matches!(url.scheme(),"tauri"|"about") || matches!(url.host_str(),Some("tauri.localhost"|"devtauri.localhost"))
                            || (url.scheme()=="http" && url.host_str()==Some("127.0.0.1") && url.port()==Some(port)))
                        .on_new_window(|url,_|{
                            if matches!(url.scheme(),"https"|"http") {open_in_system_browser(&url);}
                            NewWindowResponse::Deny
                        }),
                    PhysicalPosition::new(0i32,0i32),initial
                )?;
            } else {
            let scale = window.scale_factor().unwrap_or(1.0);
            let bar_h = ((TITLEBAR_CSS_PX as f64) * scale).round().max(1.0) as u32;

            // 正文 webview：先加载本地启动页，探活成功后自行跳 127.0.0.1:8877。
            // 导航白名单与外链处理保持原样。
            let handle = app.handle().clone();
            let content = window.add_child(
                WebviewBuilder::new("content", WebviewUrl::App("index.html".into()))
                    .on_navigation(|url| {
                        if is_internal(url) {
                            return true;
                        }
                        if matches!(url.scheme(), "http" | "https") {
                            open_in_system_browser(url);
                        }
                        false
                    })
                    .on_new_window(move |url, _features| {
                        if is_internal(&url) {
                            if let Some(main) = handle.get_window("main") {
                                if let Some(content) = main.get_webview("content") {
                                    let _ = content.navigate(url);
                                }
                            }
                        } else if matches!(url.scheme(), "http" | "https") {
                            open_in_system_browser(&url);
                        }
                        NewWindowResponse::Deny
                    }),
                PhysicalPosition::new(0i32, bar_h as i32),
                PhysicalSize::new(initial.width, initial.height.saturating_sub(bar_h)),
            )?;
            let _ = content;

            // 顶栏 webview：纯本地页面，拖region/按钮命令不受远程 ACL 影响。
            let _titlebar = window.add_child(
                WebviewBuilder::new("titlebar", WebviewUrl::App("titlebar.html".into())),
                PhysicalPosition::new(0i32, 0i32),
                PhysicalSize::new(initial.width, bar_h),
            )?;
            }

            // 顶边缩放热区：盖住整个窗口的镂空子窗，只留下顶边一条环带。
            // 左/右/底三边和四个角由阴影垫层的系统边框原生提供缩放；
            // 最大化时环带缩到零尺寸。必须在两个 webview 之后创建，
            // 天然处于最顶层；镂空区域点击穿透到下方 webview。
            if let Ok(parent) = window.hwnd() {
                let edge = resize_hittest::attach_resize_edges(parent.0 as isize);
                RESIZE_EDGE_HWND.store(edge, std::sync::atomic::Ordering::Relaxed);
            }

            layout_shell(&window);
            sync_titlebar(&window);

            // 窗口缩放、贴靠、最大化、DPI 变化都会重排两个 webview 并同步图标。
            let win_resize = window.clone();
            window.on_window_event(move |event| {
                match event {
                    WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. } => {
                        layout_shell(&win_resize);
                        sync_titlebar(&win_resize);
                    }
                    _ => {}
                }
            });

            window.show()?;
            window.set_focus()?;
            if let Some(updates)=updates {
                installed::watch_updates(updates, app.handle().clone());
            }
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("error while running yangmao ops shell");
}
