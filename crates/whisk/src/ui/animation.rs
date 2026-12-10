//! Animation policy. Owner: ui.
//!
//! Decision: the switcher appears and changes selection with no animation at
//! all. Priority 2 is "appears instantly", and every animation frame on a
//! software surface is a repaint we would rather not pay for; DWM transitions
//! are forced off in `backdrop::apply` so the system does not fade the popup in
//! either. The config switch `animation` and the system setting
//! (`SPI_GETCLIENTAREAANIMATION`) are honoured by [`enabled`], which any future
//! animation must check first; when either is off nothing may move.

use windows::Win32::UI::WindowsAndMessaging::{SPI_GETCLIENTAREAANIMATION, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SystemParametersInfoW};
use windows::core::BOOL;

/// True when both the user's config and Windows allow animations.
pub fn enabled(config_animation: bool) -> bool {
    if !config_animation {
        return false;
    }
    let mut on = BOOL::from(true);
    // SAFETY: `on` is a live BOOL, the size this action writes.
    let ok = unsafe {
        SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, Some(&mut on as *mut BOOL as _), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0))
    };
    ok.is_err() || on.as_bool()
}
