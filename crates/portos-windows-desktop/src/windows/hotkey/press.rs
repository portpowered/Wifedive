//! Track releases from the confirmed Windows press through hook startup.

use std::cell::Cell;
use std::ptr;

use crate::keys::HeldPress;
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, HC_ACTION, HHOOK, KBDLLHOOKSTRUCT, SMTO_ABORTIFHUNG, SMTO_BLOCK, SendMessageTimeoutW, SetWindowsHookExW,
    UnhookWindowsHookEx, WH_KEYBOARD_LL, WM_KEYUP, WM_SYSKEYUP, WM_USER,
};

use super::HotkeyError;

/// Window-private message. Its arguments and result are integers across processes.
pub(super) const HELD_PRESS: u32 = WM_USER + 37;
const QUERY_TIMEOUT_MS: u32 = 50;

#[derive(Clone, Copy)]
struct Press {
    id: u32,
    binding: [u8; 2],
    held: HeldPress,
}

thread_local! {
    // The watch and the hotkey window run on the same message loop.
    static PRESS: Cell<Option<Press>> = const { Cell::new(None) };
    static NEXT: Cell<u32> = const { Cell::new(0) };
}

pub(super) fn confirm(binding: [u8; 2]) -> [u32; 2] {
    let id = NEXT.with(|next| {
        let id = next.get().wrapping_add(1);
        next.set(id);
        id
    });
    let held = HeldPress::snapshot(binding, |vk| {
        // SAFETY: reads the current state of this virtual key.
        unsafe { GetAsyncKeyState(i32::from(vk)) < 0 }
    });
    PRESS.set(Some(Press { id, binding, held }));
    [std::process::id(), id]
}

pub(super) fn mask(id: WPARAM) -> LRESULT {
    PRESS.get().filter(|press| press.id as usize == id).map_or(0, |press| isize::try_from(press.held.mask()).unwrap_or_default())
}

/// Query only after the call's keyboard hook has been installed. Events after
/// the reply will also be seen by that hook. A missing lease masks no keys.
pub(super) fn query(hwnd: HWND, id: u32) -> HeldPress {
    let mut result = 0;
    // SAFETY: hwnd names the message window; the private message sends only
    // integers. The output pointer is valid for the duration of the call.
    let answered =
        unsafe { SendMessageTimeoutW(hwnd, HELD_PRESS, id as usize, 0, SMTO_ABORTIFHUNG | SMTO_BLOCK, QUERY_TIMEOUT_MS, &raw mut result) };
    if answered == 0 { HeldPress::default() } else { HeldPress::from_mask(u16::try_from(result).unwrap_or_default()) }
}

pub(super) struct Watch(HHOOK);

impl Watch {
    pub(super) fn start() -> Result<Self, HotkeyError> {
        // SAFETY: the null name asks for this executable's module.
        let module = unsafe { GetModuleHandleW(ptr::null()) };
        // SAFETY: callback has the required signature and lives for the program.
        let hook = unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard), module, 0) };
        if hook.is_null() { Err(HotkeyError::last(false)) } else { Ok(Self(hook)) }
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        PRESS.set(None);
        // SAFETY: this watch owns the installed hook and unhooks it once.
        unsafe { UnhookWindowsHookEx(self.0) };
    }
}

unsafe extern "system" fn keyboard(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if code == HC_ACTION.cast_signed()
        && matches!(u32::try_from(wp).ok(), Some(WM_KEYUP | WM_SYSKEYUP))
        && lp != 0
        && let Some(mut press) = PRESS.get()
    {
        // SAFETY: WH_KEYBOARD_LL supplies a valid KBDLLHOOKSTRUCT for HC_ACTION.
        let info = unsafe { &*(lp as *const KBDLLHOOKSTRUCT) };
        if let Ok(vk) = u8::try_from(info.vkCode) {
            press.held.release(press.binding, vk);
            PRESS.set(Some(press));
        }
    }
    // SAFETY: pass the hook arguments on unchanged.
    unsafe { CallNextHookEx(ptr::null_mut(), code, wp, lp) }
}
