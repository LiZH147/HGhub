use serde_json::{json, Value};
use tauri::Manager;
use tauri_plugin_opener::OpenerExt;

#[cfg(target_os = "android")]
pub struct OrientationPlugin(pub tauri::plugin::PluginHandle<tauri::Wry>);

#[cfg(target_os = "android")]
#[tauri::command]
pub async fn set_orientation(landscape: bool, plugin: tauri::State<'_, OrientationPlugin>) -> Result<(), String> {
    plugin.0.run_mobile_plugin_async::<()>("setOrientation", serde_json::json!({"landscape": landscape})).await
        .map_err(|error| error.to_string())
}

#[cfg(target_os = "ios")]
static IOS_STATUS_BAR_HIDDEN: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

#[cfg(target_os = "ios")]
static IOS_STATUS_BAR_HOOK: std::sync::Once = std::sync::Once::new();

#[cfg(target_os = "ios")]
static IOS_PREVIOUS_ORIENTATION: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

#[cfg(any(target_os = "ios", test))]
mod ios_orientation {
    use std::sync::atomic::{AtomicUsize, Ordering};

    pub const MASK_PORTRAIT: usize = 1 << 1;
    pub const MASK_LANDSCAPE: usize = (1 << 3) | (1 << 4);

    /// Map UIInterfaceOrientation (1=Portrait, 2=PortraitUpsideDown,
    /// 3=LandscapeRight, 4=LandscapeLeft) to a restore mask.
    pub fn restore_mask_from_interface_orientation(raw: isize) -> usize {
        match raw {
            1 => MASK_PORTRAIT,
            2 => 1 << 2,
            3 | 4 => MASK_LANDSCAPE,
            _ => 0,
        }
    }

    /// Compute the UIInterfaceOrientationMask to request for `set_orientation`.
    /// Mirrors Android's OrientationPlugin: only restores an orientation saved
    /// before a forced landscape transition, so exiting playback never forces
    /// a landscape iPad (or already-landscape scene) back to portrait.
    pub fn next_orientation_mask(
        previous: &AtomicUsize,
        landscape: bool,
        current_raw: isize,
        is_ipad: bool,
    ) -> Option<usize> {
        if landscape {
            let current_mask = restore_mask_from_interface_orientation(current_raw);
            if current_mask == MASK_LANDSCAPE {
                return None;
            }
            let save_mask = if current_mask != 0 {
                current_mask
            } else if !is_ipad {
                MASK_PORTRAIT
            } else {
                0
            };
            if save_mask != 0 {
                let _ = previous.compare_exchange(0, save_mask, Ordering::Relaxed, Ordering::Relaxed);
            }
            Some(MASK_LANDSCAPE)
        } else {
            let saved = previous.swap(0, Ordering::Relaxed);
            (saved != 0).then_some(saved)
        }
    }
}

#[cfg(target_os = "ios")]
extern "C" fn ios_prefers_status_bar_hidden(
    _this: *mut objc2::runtime::AnyObject,
    _cmd: objc2::runtime::Sel,
) -> objc2::runtime::Bool {
    objc2::runtime::Bool::new(IOS_STATUS_BAR_HIDDEN.load(std::sync::atomic::Ordering::Relaxed))
}

#[cfg(target_os = "ios")]
extern "C" fn ios_prefers_home_indicator_auto_hidden(
    _this: *mut objc2::runtime::AnyObject,
    _cmd: objc2::runtime::Sel,
) -> objc2::runtime::Bool {
    objc2::runtime::Bool::new(IOS_STATUS_BAR_HIDDEN.load(std::sync::atomic::Ordering::Relaxed))
}

#[cfg(target_os = "ios")]
#[tauri::command]
pub fn set_orientation(app: tauri::AppHandle, landscape: bool) -> Result<(), String> {
    IOS_STATUS_BAR_HIDDEN.store(landscape, std::sync::atomic::Ordering::Relaxed);
    app.run_on_main_thread(move || {
        use objc2::rc::Retained;
        use objc2::runtime::{AnyClass, AnyObject, Bool, Sel};
        use objc2::{msg_send, sel};
        use std::ffi::{c_char, c_void};

        extern "C" {
            fn object_getClass(obj: *const AnyObject) -> *mut AnyClass;
            fn class_replaceMethod(
                cls: *mut AnyClass,
                name: Sel,
                imp: unsafe extern "C" fn(),
                types: *const c_char,
            ) -> Option<unsafe extern "C" fn()>;
        }

        // SAFETY: Runs on the main thread; all ObjC classes and selectors are standard UIKit APIs (iOS 16+).
        unsafe {
            let Some(app_cls) = AnyClass::get(c"UIApplication") else { return };
            let Some(scene_cls) = AnyClass::get(c"UIWindowScene") else { return };
            let Some(prefs_cls) = AnyClass::get(c"UIWindowSceneGeometryPreferencesIOS") else { return };

            let shared_app: *mut AnyObject = msg_send![app_cls, sharedApplication];
            if shared_app.is_null() {
                return;
            }
            let scenes: *mut AnyObject = msg_send![shared_app, connectedScenes];
            if scenes.is_null() {
                return;
            }
            let all_scenes: *mut AnyObject = msg_send![scenes, allObjects];
            if all_scenes.is_null() {
                return;
            }
            let count: usize = msg_send![all_scenes, count];

            let mut current_orientation: isize = 0;
            let mut found_scene = false;
            for i in 0..count {
                let scene: *mut AnyObject = msg_send![all_scenes, objectAtIndex: i];
                if scene.is_null() {
                    continue;
                }
                let is_window_scene: Bool = msg_send![scene, isKindOfClass: scene_cls];
                if !is_window_scene.as_bool() {
                    continue;
                }
                found_scene = true;
                // UISceneActivationStateForegroundActive == 0
                let activation_state: isize = msg_send![scene, activationState];
                let orientation: isize = msg_send![scene, interfaceOrientation];
                if activation_state == 0 {
                    current_orientation = orientation;
                    break;
                }
                if current_orientation == 0 {
                    current_orientation = orientation;
                }
            }
            if !found_scene {
                return;
            }

            let is_ipad = AnyClass::get(c"UIDevice").is_some_and(|device_cls| {
                let device: *mut AnyObject = msg_send![device_cls, currentDevice];
                if device.is_null() {
                    return false;
                }
                // UIUserInterfaceIdiomPad == 1
                let idiom: isize = msg_send![device, userInterfaceIdiom];
                idiom == 1
            });

            let target_mask = ios_orientation::next_orientation_mask(
                &IOS_PREVIOUS_ORIENTATION,
                landscape,
                current_orientation,
                is_ipad,
            );

            for i in 0..count {
                let scene: *mut AnyObject = msg_send![all_scenes, objectAtIndex: i];
                if scene.is_null() {
                    continue;
                }
                let is_window_scene: Bool = msg_send![scene, isKindOfClass: scene_cls];
                if !is_window_scene.as_bool() {
                    continue;
                }
                if let Some(mask) = target_mask {
                    let alloc: *mut AnyObject = msg_send![prefs_cls, alloc];
                    if !alloc.is_null() {
                        let prefs: *mut AnyObject = msg_send![alloc, initWithInterfaceOrientations: mask];
                        if let Some(prefs) = Retained::from_raw(prefs) {
                            let nil_handler: *const c_void = std::ptr::null();
                            let _: () = msg_send![
                                scene,
                                requestGeometryUpdateWithPreferences: &*prefs,
                                errorHandler: nil_handler
                            ];
                        }
                    }
                }

                // Update rootViewController status bar & home indicator visibility.
                let windows: *mut AnyObject = msg_send![scene, windows];
                if windows.is_null() {
                    continue;
                }
                let win_count: usize = msg_send![windows, count];
                for w in 0..win_count {
                    let window: *mut AnyObject = msg_send![windows, objectAtIndex: w];
                    if window.is_null() {
                        continue;
                    }
                    let root_vc: *mut AnyObject = msg_send![window, rootViewController];
                    if root_vc.is_null() {
                        continue;
                    }
                    IOS_STATUS_BAR_HOOK.call_once(|| {
                        let vc_cls = object_getClass(root_vc);
                        if !vc_cls.is_null() {
                            let status_imp: unsafe extern "C" fn() = std::mem::transmute(
                                ios_prefers_status_bar_hidden as extern "C" fn(*mut AnyObject, Sel) -> Bool,
                            );
                            let home_imp: unsafe extern "C" fn() = std::mem::transmute(
                                ios_prefers_home_indicator_auto_hidden as extern "C" fn(*mut AnyObject, Sel) -> Bool,
                            );
                            class_replaceMethod(vc_cls, sel!(prefersStatusBarHidden), status_imp, c"B@:".as_ptr());
                            class_replaceMethod(vc_cls, sel!(prefersHomeIndicatorAutoHidden), home_imp, c"B@:".as_ptr());
                        }
                    });
                    let _: () = msg_send![root_vc, setNeedsStatusBarAppearanceUpdate];
                    let _: () = msg_send![root_vc, setNeedsUpdateOfHomeIndicatorAutoHidden];
                }
            }
        }
    })
    .map_err(|e| e.to_string())
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
#[tauri::command]
pub fn set_orientation(landscape: bool) -> Result<(), String> {
    let _ = landscape;
    Err("当前平台不支持原生屏幕方向切换".into())
}

#[cfg(target_os = "android")]
#[tauri::command]
pub async fn set_immersive(immersive: bool, plugin: tauri::State<'_, OrientationPlugin>) -> Result<(), String> {
    plugin.0.run_mobile_plugin_async::<()>("setImmersive", serde_json::json!({"immersive": immersive})).await
        .map_err(|error| error.to_string())
}

#[cfg(target_os = "android")]
#[tauri::command]
pub async fn set_system_bar_color(color: String, plugin: tauri::State<'_, OrientationPlugin>) -> Result<(), String> {
    plugin.0.run_mobile_plugin_async::<()>("setSystemBarColor", serde_json::json!({"color": color})).await
        .map_err(|error| error.to_string())
}

#[cfg(not(target_os = "android"))]
#[tauri::command]
pub fn set_immersive(immersive: bool) -> Result<(), String> {
    let _ = immersive;
    Ok(())
}

#[cfg(not(target_os = "android"))]
#[tauri::command]
pub fn set_system_bar_color(color: String) -> Result<(), String> {
    let _ = color;
    Ok(())
}

#[tauri::command]
pub fn app_boot() -> Value {
    json!({"strict_security":crate::network_policy::strict_security()})
}
#[tauri::command]
pub fn security_set(strict: bool) -> Result<bool, String> {
    crate::network_policy::set_strict_security(strict)?;
    Ok(crate::network_policy::strict_security())
}
#[tauri::command]
pub fn debug_log(app: tauri::AppHandle, msg: String) -> Result<(), String> {
    crate::logging::append_debug(&app.path().app_data_dir().map_err(|e| e.to_string())?, &msg)
}
#[tauri::command]
pub fn open_url(app: tauri::AppHandle, url: String) -> Result<(), String> {
    let target = crate::network_policy::parse_target(&url)?;
    app.opener()
        .open_url(target.as_str(), None::<&str>)
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub fn open_external_media(app: tauri::AppHandle, url: String) -> Result<(), String> {
    hghub_hpp::model::url(&url, true, true).map_err(|e| e.message)?;
    app.opener().open_url(url, None::<&str>).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::ios_orientation::{next_orientation_mask, MASK_LANDSCAPE, MASK_PORTRAIT};
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn exit_without_prior_landscape_does_not_force_portrait() {
        let prev = AtomicUsize::new(0);
        assert_eq!(next_orientation_mask(&prev, false, 3, true), None);
        assert_eq!(next_orientation_mask(&prev, false, 4, true), None);
        assert_eq!(next_orientation_mask(&prev, false, 1, false), None);
    }

    #[test]
    fn landscape_enter_and_exit_keeps_landscape_unforced() {
        let prev = AtomicUsize::new(0);
        assert_eq!(next_orientation_mask(&prev, true, 3, true), None);
        assert_eq!(next_orientation_mask(&prev, false, 3, true), None);
        assert_eq!(next_orientation_mask(&prev, true, 4, false), None);
        assert_eq!(next_orientation_mask(&prev, false, 4, false), None);
    }

    #[test]
    fn portrait_enter_and_exit_restores_portrait_idempotently() {
        let prev = AtomicUsize::new(0);
        assert_eq!(next_orientation_mask(&prev, true, 1, true), Some(MASK_LANDSCAPE));
        // Repeated landscape request after rotation must not overwrite saved portrait.
        assert_eq!(next_orientation_mask(&prev, true, 3, true), None);
        assert_eq!(next_orientation_mask(&prev, false, 3, true), Some(MASK_PORTRAIT));
        assert_eq!(next_orientation_mask(&prev, false, 1, true), None);
    }

    #[test]
    fn unknown_orientation_only_falls_back_to_portrait_on_iphone() {
        let ipad_prev = AtomicUsize::new(0);
        assert_eq!(next_orientation_mask(&ipad_prev, true, 0, true), Some(MASK_LANDSCAPE));
        assert_eq!(next_orientation_mask(&ipad_prev, false, 3, true), None);

        let iphone_prev = AtomicUsize::new(0);
        assert_eq!(next_orientation_mask(&iphone_prev, true, 0, false), Some(MASK_LANDSCAPE));
        assert_eq!(next_orientation_mask(&iphone_prev, false, 3, false), Some(MASK_PORTRAIT));
    }
}
