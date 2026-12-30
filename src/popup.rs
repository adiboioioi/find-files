use std::ffi::c_void;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicPtr, Ordering};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Dwm::{
    DWMSBT_NONE, DWMWA_SYSTEMBACKDROP_TYPE, DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    VK_CONTROL, VK_LCONTROL, VK_LMENU, VK_LSHIFT, VK_MENU, VK_RCONTROL, VK_RMENU, VK_RSHIFT,
    VK_SHIFT,
};
use windows_sys::Win32::UI::Shell::{NOTIFYICONIDENTIFIER, Shell_NotifyIconGetRect};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, GA_ROOTOWNER, GetAncestor, GetForegroundWindow, GetWindowRect, HC_ACTION,
    HHOOK, IsWindowVisible, KBDLLHOOKSTRUCT, MSLLHOOKSTRUCT, PostMessageW, SetWindowsHookExW,
    UnhookWindowsHookEx, WH_KEYBOARD_LL, WH_MOUSE_LL, WM_APP, WM_KEYDOWN, WM_LBUTTONDOWN,
    WM_MBUTTONDOWN, WM_RBUTTONDOWN, WM_SYSKEYDOWN, WM_XBUTTONDOWN,
};

pub(crate) const OUTSIDE_CLICK: u32 = WM_APP + 13;
pub(crate) const OUTSIDE_KEY: u32 = WM_APP + 16;
static WATCHED: AtomicPtr<c_void> = AtomicPtr::new(null_mut());

pub(crate) fn backdrop_mode(window: HWND, dark: bool) {
    let mode = i32::from(dark);
    let material = DWMSBT_NONE;
    // SAFETY: DWM consumes the typed attributes during these calls.
    unsafe {
        DwmSetWindowAttribute(
            window,
            DWMWA_USE_IMMERSIVE_DARK_MODE as u32,
            (&mode as *const i32).cast(),
            size_of_val(&mode) as u32,
        );
        DwmSetWindowAttribute(
            window,
            DWMWA_SYSTEMBACKDROP_TYPE as u32,
            (&material as *const i32).cast(),
            size_of_val(&material) as u32,
        );
    }
}

pub(crate) const POPUP_WIDTH: i32 = 680;
pub(crate) const COLLAPSED_HEIGHT: i32 = 56;
pub(crate) const NO_RESULTS_HEIGHT: i32 = 100;
pub(crate) const EXPANDED_HEIGHT: i32 = 440;
pub(crate) const SETTINGS_HEIGHT: i32 = 440;

pub(crate) fn place(work: RECT, width: i32, height: i32, dpi: i32) -> RECT {
    let margin = (12 * dpi.max(96) + 48) / 96;
    let available_width = work.right - work.left;
    let available_height = work.bottom - work.top;
    let width = width.clamp(1, (available_width - 2 * margin).max(1));
    let height = height.clamp(1, (available_height - 2 * margin).max(1));
    let left = work.left + (available_width - width) / 2;
    // Anchor the top edge at 22% of the monitor work area so the search bar never
    // shifts vertically as results expand downward.
    let anchor = available_height * 22 / 100;
    let max_top = (available_height - height - margin).max(margin);
    let top = work.top + anchor.clamp(margin, max_top);
    RECT {
        left,
        top,
        right: left + width,
        bottom: top + height,
    }
}

pub(crate) struct OutsideClicks {
    mouse: HHOOK,
    keyboard: HHOOK,
}

impl OutsideClicks {
    pub fn watch(window: HWND) -> Option<Self> {
        WATCHED.store(window, Ordering::Release);
        // SAFETY: Both callbacks live in the current process. The UI thread pumps messages
        // until it drops the guard.
        let (mouse, keyboard) = unsafe {
            let module = GetModuleHandleW(null_mut());
            (
                SetWindowsHookExW(WH_MOUSE_LL, Some(mouse), module, 0),
                SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard), module, 0),
            )
        };
        if mouse.is_null() && keyboard.is_null() {
            WATCHED.store(null_mut(), Ordering::Release);
            None
        } else {
            Some(Self { mouse, keyboard })
        }
    }
}

impl Drop for OutsideClicks {
    fn drop(&mut self) {
        WATCHED.store(null_mut(), Ordering::Release);
        // SAFETY: This guard owns the live hooks, and drops on the installing UI thread.
        unsafe {
            if !self.mouse.is_null() {
                UnhookWindowsHookEx(self.mouse);
            }
            if !self.keyboard.is_null() {
                UnhookWindowsHookEx(self.keyboard);
            }
        }
    }
}

fn is_hotkey_modifier(vk: u32) -> bool {
    [
        VK_SHIFT,
        VK_LSHIFT,
        VK_RSHIFT,
        VK_CONTROL,
        VK_LCONTROL,
        VK_RCONTROL,
        VK_MENU,
        VK_LMENU,
        VK_RMENU,
    ]
    .into_iter()
    .any(|key| u32::from(key) == vk)
}

unsafe extern "system" fn keyboard(code: i32, message: WPARAM, data: LPARAM) -> LRESULT {
    // SAFETY: WH_KEYBOARD_LL supplies a KBDLLHOOKSTRUCT for HC_ACTION.
    // Post only the virtual key code and always pass the event through untouched.
    unsafe {
        if code == HC_ACTION as i32 && matches!(message as u32, WM_KEYDOWN | WM_SYSKEYDOWN) {
            let vk = (*(data as *const KBDLLHOOKSTRUCT)).vkCode;
            if !is_hotkey_modifier(vk) {
                let window = WATCHED.load(Ordering::Acquire);
                if !window.is_null() && IsWindowVisible(window) != 0 {
                    let fg = GetForegroundWindow();
                    let in_popup =
                        fg == window || (!fg.is_null() && GetAncestor(fg, GA_ROOTOWNER) == window);
                    if !in_popup {
                        PostMessageW(window, OUTSIDE_KEY, vk as usize, 0);
                    }
                }
            }
        }
        CallNextHookEx(null_mut(), code, message, data)
    }
}

unsafe extern "system" fn mouse(code: i32, message: WPARAM, data: LPARAM) -> LRESULT {
    // SAFETY: WH_MOUSE_LL supplies a screen-coordinate MSLLHOOKSTRUCT for HC_ACTION.
    // Post only the button-down position and always let Windows deliver the original click.
    unsafe {
        if code == HC_ACTION as i32
            && matches!(
                message as u32,
                WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN
            )
        {
            let window = WATCHED.load(Ordering::Acquire);
            if !window.is_null() && IsWindowVisible(window) != 0 {
                let position = (*(data as *const MSLLHOOKSTRUCT)).pt;
                let mut bounds = RECT::default();
                if GetWindowRect(window, &mut bounds) != 0 && !contains(bounds, position) {
                    PostMessageW(
                        window,
                        OUTSIDE_CLICK,
                        position.x as usize,
                        position.y as isize,
                    );
                }
            }
        }
        CallNextHookEx(null_mut(), code, message, data)
    }
}

pub(crate) fn on_tray_icon(window: HWND, position: POINT) -> bool {
    let icon = NOTIFYICONIDENTIFIER {
        cbSize: size_of::<NOTIFYICONIDENTIFIER>() as u32,
        hWnd: window,
        uID: 1,
        ..Default::default()
    };
    let mut bounds = RECT::default();
    // SAFETY: Both structures are valid throughout the Shell query.
    (unsafe { Shell_NotifyIconGetRect(&icon, &mut bounds) } >= 0) && contains(bounds, position)
}

fn contains(area: RECT, point: POINT) -> bool {
    point.x >= area.left && point.x < area.right && point.y >= area.top && point.y < area.bottom
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn anchors_top_edge_downward_on_secondary_monitor() {
        let work = RECT {
            left: -1600,
            top: -100,
            right: 0,
            bottom: 860,
        };
        let mut expected_top = None;
        for height in [COLLAPSED_HEIGHT, NO_RESULTS_HEIGHT, EXPANDED_HEIGHT] {
            let popup = place(work, POPUP_WIDTH, height, 96);
            assert_eq!((popup.left + popup.right) / 2, -800);
            if let Some(top) = expected_top {
                assert_eq!(popup.top, top, "top edge must stay fixed as height grows");
            } else {
                expected_top = Some(popup.top);
                assert_eq!(popup.top, -100 + 960 * 22 / 100);
            }
            assert!(popup.bottom <= work.bottom - 12);
        }
    }

    #[test]
    fn scales_insets_for_high_dpi_displays() {
        let work = RECT {
            left: 0,
            top: 0,
            right: 1000,
            bottom: 600,
        };
        let popup_150 = place(work, POPUP_WIDTH * 144 / 96, EXPANDED_HEIGHT * 144 / 96, 144);
        assert!(popup_150.left >= 18);
        assert!(popup_150.right <= work.right - 18);
        assert!(popup_150.top >= 18);
        assert!(popup_150.bottom <= work.bottom - 18);
    }

    #[test]
    fn skips_bare_hotkey_modifiers_only() {
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
            VK_ESCAPE, VK_LWIN, VK_RETURN, VK_RWIN, VK_SPACE,
        };
        for modifier in [
            VK_SHIFT,
            VK_LSHIFT,
            VK_RSHIFT,
            VK_CONTROL,
            VK_LCONTROL,
            VK_RCONTROL,
            VK_MENU,
            VK_LMENU,
            VK_RMENU,
        ] {
            assert!(is_hotkey_modifier(u32::from(modifier)));
        }
        for key in [
            u32::from(b'A'),
            u32::from(b'Z'),
            u32::from(VK_SPACE),
            u32::from(VK_RETURN),
            u32::from(VK_ESCAPE),
            u32::from(VK_LWIN),
            u32::from(VK_RWIN),
        ] {
            assert!(!is_hotkey_modifier(key));
        }
    }
}
