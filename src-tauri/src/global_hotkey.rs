//! Lightweight Windows-native global hotkey listener using a dedicated `HWND_MESSAGE`
//! loop and Win32 `RegisterHotKey` / `UnregisterHotKey` (zero idle CPU, zero extra crates).

use std::ffi::c_void;
use std::sync::{
    atomic::{AtomicBool, AtomicIsize, Ordering},
    mpsc, Arc, Mutex,
};
use std::time::Duration;

const HOTKEY_ID: i32 = 0x4845; // "HE"
const MOD_ALT: u32 = 0x0001;
const MOD_CONTROL: u32 = 0x0002;
const MOD_SHIFT: u32 = 0x0004;
const MOD_WIN: u32 = 0x0008;
const MOD_NOREPEAT: u32 = 0x4000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedHotkey {
    pub modifiers: u32,
    pub vk: u32,
    pub canonical: String,
}

/// Parses human-readable accelerator strings like `"Alt+Space"`, `"Ctrl+Shift+H"`,
/// `"Alt+Shift+Q"` into Win32 `(modifiers, vk)` pairs. Rejects bare keys without modifiers.
pub fn parse_accelerator(raw: &str) -> Result<ParsedHotkey, &'static str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 64 {
        return Err("HOTKEY_INVALID");
    }
    let mut mods: u32 = 0;
    let mut vk: Option<(u32, String)> = None;
    for part in trimmed.split('+').map(str::trim).filter(|s| !s.is_empty()) {
        let upper = part.to_ascii_uppercase();
        match upper.as_str() {
            "CTRL" | "CONTROL" | "COMMANDORCONTROL" => mods |= MOD_CONTROL,
            "ALT" | "OPTION" => mods |= MOD_ALT,
            "SHIFT" => mods |= MOD_SHIFT,
            "WIN" | "SUPER" | "META" | "CMD" => mods |= MOD_WIN,
            _ => {
                if vk.is_some() {
                    return Err("HOTKEY_INVALID");
                }
                vk = Some(parse_key_token(&upper)?);
            }
        }
    }
    if mods == 0 {
        return Err("HOTKEY_MODIFIER_REQUIRED");
    }
    let (key_code, key_label) = vk.ok_or("HOTKEY_INVALID")?;
    // Disallow Win+L / Ctrl+Alt+Delete style reserved combos.
    if (mods == MOD_WIN && key_code == 0x4C)
        || (mods == (MOD_CONTROL | MOD_ALT) && key_code == 0x2E)
    {
        return Err("HOTKEY_RESERVED");
    }
    let mut labels: Vec<&str> = Vec::new();
    if mods & MOD_CONTROL != 0 {
        labels.push("Ctrl");
    }
    if mods & MOD_ALT != 0 {
        labels.push("Alt");
    }
    if mods & MOD_SHIFT != 0 {
        labels.push("Shift");
    }
    if mods & MOD_WIN != 0 {
        labels.push("Win");
    }
    labels.push(&key_label);
    Ok(ParsedHotkey {
        modifiers: mods | MOD_NOREPEAT,
        vk: key_code,
        canonical: labels.join("+"),
    })
}

fn parse_key_token(upper: &str) -> Result<(u32, String), &'static str> {
    if upper.len() == 1 {
        let b = upper.as_bytes()[0];
        if b.is_ascii_uppercase() || b.is_ascii_digit() {
            return Ok((u32::from(b), upper.to_owned()));
        }
    }
    if let Some(rest) = upper.strip_prefix('F') {
        if let Ok(n) = rest.parse::<u32>() {
            if (1..=12).contains(&n) {
                return Ok((0x70 + (n - 1), format!("F{n}")));
            }
        }
    }
    match upper {
        "SPACE" => Ok((0x20, "Space".to_owned())),
        "TAB" => Ok((0x09, "Tab".to_owned())),
        "ENTER" | "RETURN" => Ok((0x0D, "Enter".to_owned())),
        "BACKSPACE" => Ok((0x08, "Backspace".to_owned())),
        "HOME" => Ok((0x24, "Home".to_owned())),
        "END" => Ok((0x23, "End".to_owned())),
        "PAGEUP" => Ok((0x21, "PageUp".to_owned())),
        "PAGEDOWN" => Ok((0x22, "PageDown".to_owned())),
        "UP" => Ok((0x26, "Up".to_owned())),
        "DOWN" => Ok((0x28, "Down".to_owned())),
        "LEFT" => Ok((0x25, "Left".to_owned())),
        "RIGHT" => Ok((0x27, "Right".to_owned())),
        "INSERT" => Ok((0x2D, "Insert".to_owned())),
        "DELETE" => Ok((0x2E, "Delete".to_owned())),
        "`" | "BACKQUOTE" | "GRAVE" => Ok((0xC0, "`".to_owned())),
        "-" | "MINUS" => Ok((0xBD, "-".to_owned())),
        "=" | "EQUAL" => Ok((0xBB, "=".to_owned())),
        "[" | "BRACKETLEFT" => Ok((0xDB, "[".to_owned())),
        "]" | "BRACKETRIGHT" => Ok((0xDD, "]".to_owned())),
        "/" | "SLASH" => Ok((0xBF, "/".to_owned())),
        "\\" | "BACKSLASH" => Ok((0xDC, "\\".to_owned())),
        ";" | "SEMICOLON" => Ok((0xBA, ";".to_owned())),
        "'" | "QUOTE" => Ok((0xDE, "'".to_owned())),
        "," | "COMMA" => Ok((0xBC, ",".to_owned())),
        "." | "PERIOD" => Ok((0xBE, ".".to_owned())),
        _ => Err("HOTKEY_INVALID"),
    }
}

struct PendingCommand {
    enabled: bool,
    parsed: Option<ParsedHotkey>,
    reply: mpsc::Sender<Result<(), String>>,
}

pub struct GlobalHotkey {
    hwnd: Arc<AtomicIsize>,
    closed: Arc<AtomicBool>,
    pending: Arc<Mutex<Option<PendingCommand>>>,
    apply_lock: Mutex<()>,
    worker: Mutex<Option<std::thread::JoinHandle<()>>>,
    disabled: bool,
}

impl GlobalHotkey {
    pub fn disabled() -> Self {
        Self {
            hwnd: Arc::new(AtomicIsize::new(0)),
            closed: Arc::new(AtomicBool::new(true)),
            pending: Arc::new(Mutex::new(None)),
            apply_lock: Mutex::new(()),
            worker: Mutex::new(None),
            disabled: true,
        }
    }

    pub fn start(on_trigger: Arc<dyn Fn() + Send + Sync + 'static>) -> Self {
        let hwnd = Arc::new(AtomicIsize::new(0));
        let closed = Arc::new(AtomicBool::new(false));
        let pending: Arc<Mutex<Option<PendingCommand>>> = Arc::new(Mutex::new(None));
        let (ready_tx, ready_rx) = mpsc::channel::<()>();

        let t_hwnd = Arc::clone(&hwnd);
        let t_closed = Arc::clone(&closed);
        let t_pending = Arc::clone(&pending);
        let handle = std::thread::Builder::new()
            .name("helm-global-hotkey".to_owned())
            .spawn(move || {
                win::run_loop(t_hwnd, t_closed, t_pending, on_trigger, ready_tx);
            })
            .ok();
        let _ = ready_rx.recv_timeout(Duration::from_secs(2));
        Self {
            hwnd,
            closed,
            pending,
            apply_lock: Mutex::new(()),
            worker: Mutex::new(handle),
            disabled: false,
        }
    }

    pub fn apply(&self, enabled: bool, accelerator: &str) -> Result<String, String> {
        let _guard = self
            .apply_lock
            .lock()
            .map_err(|_| "HOTKEY_UNAVAILABLE".to_owned())?;
        let parsed = if enabled {
            Some(parse_accelerator(accelerator).map_err(str::to_owned)?)
        } else {
            parse_accelerator(accelerator).ok()
        };
        let canonical = parsed
            .as_ref()
            .map(|p| p.canonical.clone())
            .unwrap_or_else(|| "Alt+Space".to_owned());

        if self.disabled || self.closed.load(Ordering::Acquire) {
            return Ok(canonical);
        }
        let raw = self.hwnd.load(Ordering::Acquire);
        if raw == 0 {
            return if enabled {
                Err("HOTKEY_UNAVAILABLE".to_owned())
            } else {
                Ok(canonical)
            };
        }
        let (tx, rx) = mpsc::channel();
        {
            let mut slot = self
                .pending
                .lock()
                .map_err(|_| "HOTKEY_UNAVAILABLE".to_owned())?;
            *slot = Some(PendingCommand {
                enabled,
                parsed,
                reply: tx,
            });
        }
        win::post_apply(raw);
        match rx.recv_timeout(Duration::from_secs(2)) {
            Ok(Ok(())) => Ok(canonical),
            Ok(Err(code)) => Err(code),
            Err(_) => Err("HOTKEY_UNAVAILABLE".to_owned()),
        }
    }

    pub fn close(&self) {
        self.closed.store(true, Ordering::Release);
        let raw = self.hwnd.load(Ordering::Acquire);
        if raw != 0 {
            win::post_close(raw);
        }
        if let Ok(mut guard) = self.worker.lock() {
            if let Some(handle) = guard.take() {
                if handle.thread().id() != std::thread::current().id() {
                    let _ = handle.join();
                }
            }
        }
    }
}

impl Drop for GlobalHotkey {
    fn drop(&mut self) {
        self.close();
    }
}

mod win {
    use super::*;
    use windows::{
        core::w,
        Win32::{
            Foundation::{HWND, LPARAM, LRESULT, WPARAM},
            UI::WindowsAndMessaging::{
                CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW,
                GetWindowLongPtrW, PostMessageW, PostQuitMessage, RegisterClassW,
                SetWindowLongPtrW, TranslateMessage, GWLP_USERDATA, HWND_MESSAGE, MSG,
                WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP, WM_CLOSE, WM_DESTROY, WM_HOTKEY,
                WM_NCDESTROY, WNDCLASSW,
            },
        },
    };

    const WM_APP_APPLY: u32 = WM_APP + 11;

    #[link(name = "user32")]
    extern "system" {
        fn RegisterHotKey(hwnd: *mut c_void, id: i32, fs_modifiers: u32, vk: u32) -> i32;
        fn UnregisterHotKey(hwnd: *mut c_void, id: i32) -> i32;
    }

    struct LoopCtx {
        hwnd_slot: Arc<AtomicIsize>,
        pending: Arc<Mutex<Option<PendingCommand>>>,
        on_trigger: Arc<dyn Fn() + Send + Sync + 'static>,
        current: Option<ParsedHotkey>,
    }

    pub(super) fn post_apply(raw: isize) {
        if raw != 0 {
            let hwnd = HWND(raw as *mut c_void);
            let _ = unsafe { PostMessageW(Some(hwnd), WM_APP_APPLY, WPARAM(0), LPARAM(0)) };
        }
    }

    pub(super) fn post_close(raw: isize) {
        if raw != 0 {
            let hwnd = HWND(raw as *mut c_void);
            let _ = unsafe { PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)) };
        }
    }

    pub(super) fn run_loop(
        hwnd_slot: Arc<AtomicIsize>,
        closed: Arc<AtomicBool>,
        pending: Arc<Mutex<Option<PendingCommand>>>,
        on_trigger: Arc<dyn Fn() + Send + Sync + 'static>,
        ready_tx: mpsc::Sender<()>,
    ) {
        let class_name = w!("HelmGlobalHotkeyMessageClass");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wnd_proc),
            lpszClassName: class_name,
            ..Default::default()
        };
        unsafe { RegisterClassW(&wc) };

        let ctx = Box::new(LoopCtx {
            hwnd_slot: Arc::clone(&hwnd_slot),
            pending,
            on_trigger,
            current: None,
        });
        let ctx_ptr = Box::into_raw(ctx);

        let Ok(hwnd) = (unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                class_name,
                w!("Helm Hotkey"),
                WINDOW_STYLE(0),
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                None,
                None,
            )
        }) else {
            unsafe { drop(Box::from_raw(ctx_ptr)) };
            let _ = ready_tx.send(());
            return;
        };

        unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, ctx_ptr as isize) };
        hwnd_slot.store(hwnd.0 as isize, Ordering::Release);
        let _ = ready_tx.send(());

        if closed.load(Ordering::Acquire) {
            let _ = unsafe { DestroyWindow(hwnd) };
        }

        let mut msg = MSG::default();
        while unsafe { GetMessageW(&mut msg, None, 0, 0).0 > 0 } {
            let _ = unsafe { TranslateMessage(&msg) };
            unsafe { DispatchMessageW(&msg) };
        }
        hwnd_slot.store(0, Ordering::Release);
    }

    unsafe extern "system" fn wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut LoopCtx;
        if ptr.is_null() {
            return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
        }
        let ctx = unsafe { &mut *ptr };
        match msg {
            WM_APP_APPLY => {
                let cmd = ctx.pending.lock().ok().and_then(|mut g| g.take());
                if let Some(cmd) = cmd {
                    let previous = ctx.current.take();
                    if previous.is_some() {
                        unsafe { UnregisterHotKey(hwnd.0, HOTKEY_ID) };
                    }
                    let res = if cmd.enabled {
                        if let Some(parsed) = cmd.parsed {
                            let ok = unsafe {
                                RegisterHotKey(hwnd.0, HOTKEY_ID, parsed.modifiers, parsed.vk)
                            };
                            if ok != 0 {
                                ctx.current = Some(parsed);
                                Ok(())
                            } else {
                                // Roll back to the previous OS registration so conflict never leaves hotkey dead.
                                if let Some(prev) = previous {
                                    let restored = unsafe {
                                        RegisterHotKey(hwnd.0, HOTKEY_ID, prev.modifiers, prev.vk)
                                    };
                                    if restored != 0 {
                                        ctx.current = Some(prev);
                                    }
                                }
                                Err("HOTKEY_CONFLICT".to_owned())
                            }
                        } else {
                            if let Some(prev) = previous {
                                let restored = unsafe {
                                    RegisterHotKey(hwnd.0, HOTKEY_ID, prev.modifiers, prev.vk)
                                };
                                if restored != 0 {
                                    ctx.current = Some(prev);
                                }
                            }
                            Err("HOTKEY_INVALID".to_owned())
                        }
                    } else {
                        Ok(())
                    };
                    let _ = cmd.reply.send(res);
                }
                LRESULT(0)
            }
            WM_HOTKEY => {
                if wparam.0 as i32 == HOTKEY_ID {
                    (ctx.on_trigger)();
                }
                LRESULT(0)
            }
            WM_CLOSE => {
                if ctx.current.take().is_some() {
                    unsafe { UnregisterHotKey(hwnd.0, HOTKEY_ID) };
                }
                let _ = unsafe { DestroyWindow(hwnd) };
                LRESULT(0)
            }
            WM_DESTROY => {
                ctx.hwnd_slot.store(0, Ordering::Release);
                if ctx.current.take().is_some() {
                    unsafe { UnregisterHotKey(hwnd.0, HOTKEY_ID) };
                }
                unsafe { PostQuitMessage(0) };
                LRESULT(0)
            }
            WM_NCDESTROY => {
                unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) };
                unsafe { drop(Box::from_raw(ptr)) };
                LRESULT(0)
            }
            _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_standard_and_canonicalizes_accelerators() {
        let a = parse_accelerator("alt + space").expect("alt+space");
        assert_eq!(a.canonical, "Alt+Space");
        assert_eq!(a.vk, 0x20);
        assert_eq!(a.modifiers, MOD_ALT | MOD_NOREPEAT);

        let b = parse_accelerator("shift+ctrl+h").expect("ctrl+shift+h");
        assert_eq!(b.canonical, "Ctrl+Shift+H");
        assert_eq!(b.vk, u32::from(b'H'));

        let c = parse_accelerator("Alt+F12").expect("alt+f12");
        assert_eq!(c.canonical, "Alt+F12");
        assert_eq!(c.vk, 0x7B);
    }

    #[test]
    fn rejects_bare_and_reserved_accelerators() {
        assert_eq!(parse_accelerator("Space").unwrap_err(), "HOTKEY_MODIFIER_REQUIRED");
        assert_eq!(parse_accelerator("Win+L").unwrap_err(), "HOTKEY_RESERVED");
        assert_eq!(parse_accelerator("Ctrl+Alt+Delete").unwrap_err(), "HOTKEY_RESERVED");
        assert_eq!(parse_accelerator("Ctrl+A+B").unwrap_err(), "HOTKEY_INVALID");
        assert_eq!(parse_accelerator("").unwrap_err(), "HOTKEY_INVALID");
    }
}
