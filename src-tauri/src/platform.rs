//! Run blocking capture/clipboard operations on `tauri::async_runtime::spawn_blocking`.
//! Showing a nonactivating window is the exception and requires the main thread.
//! In particular, do not activate the EchoLingo window before `selected_text`.

use serde_json::{json, Value};

#[cfg(any(target_os = "windows", test))]
#[path = "capture_exclusion.rs"]
mod capture_exclusion;
#[cfg(target_os = "windows")]
pub use capture_exclusion::CaptureWindowExclusion;

const NATIVE_CANCELLED: &str = "CANCELLED: Native task was superseded.";
type NativeCancel = std::sync::Arc<std::sync::atomic::AtomicBool>;
fn cancelled(cancel: Option<&NativeCancel>) -> bool {
    cancel.is_some_and(|c| c.load(std::sync::atomic::Ordering::SeqCst))
}

pub fn selected_text_cancelable(cancel: NativeCancel) -> Result<String, String> {
    cancellable_text("selected-text", cancel)
}

/// Snapshot at the shortcut, not when a queued worker finally starts. The
/// Swift endpoint reads process/window identity, never text. If CG z-order
/// cannot identify the source, it anchors the public AX focused window now.
#[cfg(target_os = "macos")]
pub fn macos_selection_source() -> Result<Value, String> {
    run("selection-source", None)?
        .get("source")
        .filter(|value| value.is_object())
        .cloned()
        .ok_or_else(|| "NATIVE_PROTOCOL: Missing selection request source.".into())
}

#[cfg(target_os = "macos")]
pub fn selected_text_from_source_cancelable(
    cancel: NativeCancel,
    mut source: Value,
    allow_selection_copy_preview: bool,
) -> Result<(String, bool), String> {
    if cancelled(Some(&cancel)) {
        return Err(NATIVE_CANCELLED.into());
    }
    source["allowSelectionCopyPreview"] = json!(allow_selection_copy_preview);
    let result = run("selected-text", Some(&source.to_string()));
    if cancelled(Some(&cancel)) {
        return Err(NATIVE_CANCELLED.into());
    }
    let response = result?;
    let text = response
        .get("text")
        .and_then(Value::as_str)
        .ok_or("NATIVE_PROTOCOL: Native helper returned no text field.")?;
    let copy_preview = match response.get("requiresCopyPreview") {
        None | Some(Value::Bool(false)) => false,
        Some(Value::Bool(true)) if allow_selection_copy_preview && !text.trim().is_empty() => true,
        _ => return Err("NATIVE_PROTOCOL: Invalid selection copy preview.".into()),
    };
    Ok((text.to_owned(), copy_preview))
}
#[cfg(target_os = "windows")]
pub fn selected_text_with_strategy_cancelable(
    cancel: NativeCancel,
    strategy: crate::model::WindowsSelectionStrategy,
    attempt: SelectionAttempt,
) -> Result<String, String> {
    run_windows_selection("selected-text", None, Some(cancel), strategy, Some(attempt))?
        .get("text")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| "NATIVE_PROTOCOL: Native helper returned no text field.".into())
}
pub fn capture_ocr_cancelable(cancel: NativeCancel) -> Result<String, String> {
    cancellable_text("capture-ocr", cancel)
}
pub fn capture_image_cancelable(cancel: NativeCancel) -> Result<String, String> {
    image_response(run_cancelable("capture-image", cancel)?)
}
#[derive(Clone, Debug, serde::Deserialize)]
pub struct ScreenshotScreen {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}
#[derive(Clone, Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScreenshotGeometry {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    pub screen_x: f64,
    pub screen_y: f64,
    pub screen_width: f64,
    pub screen_height: f64,
    pub scale: f64,
    #[serde(default)]
    pub screens: Vec<ScreenshotScreen>,
}
impl ScreenshotGeometry {
    pub fn validate(&self) -> Result<(), String> {
        let values = [
            self.x,
            self.y,
            self.width,
            self.height,
            self.screen_x,
            self.screen_y,
            self.screen_width,
            self.screen_height,
            self.scale,
        ];
        if values.iter().any(|v| !v.is_finite())
            || self.width <= 0.0
            || self.height <= 0.0
            || self.screen_width <= 0.0
            || self.screen_height <= 0.0
            || self.scale <= 0.0
            || self.scale > 8.0
            || self.screen_width > 65536.0
            || self.screen_height > 65536.0
            || self.x < self.screen_x - 1.0
            || self.y < self.screen_y - 1.0
            || self.x + self.width > self.screen_x + self.screen_width + 1.0
            || self.y + self.height > self.screen_y + self.screen_height + 1.0
        {
            return Err("SCREENSHOT_GEOMETRY: 无法验证原地截图坐标，请重新截图".into());
        }
        if self.screens.len() > 64
            || self.screens.iter().any(|screen| {
                [screen.x, screen.y, screen.width, screen.height]
                    .iter()
                    .any(|v| !v.is_finite())
                    || screen.width <= 0.0
                    || screen.height <= 0.0
                    || screen.x < self.screen_x - 1.0
                    || screen.y < self.screen_y - 1.0
                    || screen.x + screen.width > self.screen_x + self.screen_width + 1.0
                    || screen.y + screen.height > self.screen_y + self.screen_height + 1.0
            })
        {
            return Err("SCREENSHOT_GEOMETRY: 截图显示器边界无效".into());
        }
        Ok(())
    }
}
/// Native F1 selector actions only. File-open sessions never carry an action.
#[derive(Clone, Copy, Debug, serde::Deserialize, serde::Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ScreenshotInitialAction {
    Select,
    Rectangle,
    Arrow,
    Text,
    Number,
    Pen,
    Highlight,
    Mosaic,
    Solid,
    Crop,
    Copy,
    Save,
    Pin,
}

#[derive(Clone)]
pub struct ScreenshotSelection {
    pub geometry: ScreenshotGeometry,
    pub plan: Value,
}
fn screenshot_response_geometry(response: &Value) -> Result<ScreenshotGeometry, String> {
    let mut geometry: ScreenshotGeometry = serde_json::from_value(
        response
            .get("captureGeometry")
            .cloned()
            .ok_or("SCREENSHOT_GEOMETRY: 缺少选区坐标")?,
    )
    .map_err(|_| "SCREENSHOT_GEOMETRY: 选区坐标无效")?;
    geometry.screens = serde_json::from_value(
        response
            .get("captureScreens")
            .cloned()
            .ok_or("SCREENSHOT_GEOMETRY: 缺少显示器边界")?,
    )
    .map_err(|_| "SCREENSHOT_GEOMETRY: 显示器边界无效")?;
    if geometry.screens.is_empty() {
        return Err("SCREENSHOT_GEOMETRY: 显示器不可用".into());
    }
    geometry.validate()?;
    Ok(geometry)
}
pub fn select_screenshot_cancelable(cancel: NativeCancel) -> Result<ScreenshotSelection, String> {
    let response = run_cancelable("select-screenshot", cancel)?;
    let plan = response
        .get("selectionPlan")
        .filter(|value| value.is_object())
        .cloned()
        .ok_or("SCREENSHOT_GEOMETRY: 缺少原生选区快照")?;
    if plan.to_string().len() > 60000 {
        return Err("SCREENSHOT_GEOMETRY: 选区快照过大".into());
    }
    Ok(ScreenshotSelection {
        geometry: screenshot_response_geometry(&response)?,
        plan,
    })
}
pub fn capture_selected_region_cancelable(
    selection: &ScreenshotSelection,
    cancel: NativeCancel,
) -> Result<(String, ScreenshotGeometry), String> {
    selection.geometry.validate()?;
    let geometry = &selection.geometry;
    #[cfg(target_os = "windows")]
    let rect = json!({"x":geometry.x as i64,"y":geometry.y as i64,
        "width":geometry.width as i64,"height":geometry.height as i64});
    #[cfg(not(target_os = "windows"))]
    let rect =
        json!({"x":geometry.x,"y":geometry.y,"width":geometry.width,"height":geometry.height});
    let input = json!({"plan": selection.plan, "rect": rect}).to_string();
    if input.len() > 65000 {
        return Err("SCREENSHOT_GEOMETRY: 选区参数过大".into());
    }
    #[cfg(target_os = "macos")]
    let response =
        run_macos_capture_cancelable_input("capture-selected-region", cancel, Some(&input))?;
    #[cfg(target_os = "windows")]
    let response = run_windows("capture-selected-region", Some(&input), Some(cancel))?;
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let response = {
        let _ = cancel;
        run("capture-selected-region", Some(&input))?
    };
    let geometry = screenshot_response_geometry(&response)?;
    Ok((image_response(response)?, geometry))
}

pub fn capture_screenshot_with_geometry_cancelable(
    cancel: NativeCancel,
) -> Result<(String, ScreenshotGeometry, ScreenshotInitialAction), String> {
    let response = run_cancelable("capture-screenshot", cancel)?;
    let mut geometry: ScreenshotGeometry = serde_json::from_value(
        response
            .get("captureGeometry")
            .cloned()
            .ok_or("SCREENSHOT_GEOMETRY: 原生截图未返回选区位置")?,
    )
    .map_err(|_| "SCREENSHOT_GEOMETRY: 原生截图选区位置无效")?;
    geometry.screens = serde_json::from_value(
        response
            .get("captureScreens")
            .cloned()
            .ok_or("SCREENSHOT_GEOMETRY: 原生截图未返回显示器边界")?,
    )
    .map_err(|_| "SCREENSHOT_GEOMETRY: 原生截图显示器边界无效")?;
    if geometry.screens.is_empty() {
        return Err("SCREENSHOT_GEOMETRY: 截图显示器已不可用".into());
    }
    geometry.validate()?;
    let action = serde_json::from_value(
        response
            .get("initialAction")
            .cloned()
            .ok_or("SCREENSHOT_ACTION: 原生截图未返回所选操作")?,
    )
    .map_err(|_| "SCREENSHOT_ACTION: 原生截图操作无效")?;
    Ok((image_response(response)?, geometry, action))
}
/// F1 screenshot only: hover/click a visible window or drag a rectangle.
/// OCR and translation continue to use the existing drag-only capture mode.
pub fn capture_screenshot_cancelable(cancel: NativeCancel) -> Result<String, String> {
    image_response(run_cancelable("capture-screenshot", cancel)?)
}
fn cancellable_text(mode: &str, cancel: NativeCancel) -> Result<String, String> {
    run_cancelable(mode, cancel)?
        .get("text")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| "NATIVE_PROTOCOL: Native helper returned no text field.".into())
}
fn run_cancelable(mode: &str, cancel: NativeCancel) -> Result<Value, String> {
    if cancelled(Some(&cancel)) {
        return Err(NATIVE_CANCELLED.into());
    }
    #[cfg(target_os = "windows")]
    {
        run_windows(mode, None, Some(cancel))
    }
    #[cfg(not(target_os = "windows"))]
    {
        #[cfg(target_os = "macos")]
        if matches!(
            mode,
            "capture-ocr"
                | "capture-image"
                | "capture-screenshot"
                | "select-screenshot"
                | "capture-selected-region"
        ) {
            return run_macos_capture_cancelable(mode, cancel);
        }
        let result = run(mode, None);
        if cancelled(Some(&cancel)) {
            Err(NATIVE_CANCELLED.into())
        } else {
            result
        }
    }
}

#[cfg(target_os = "macos")]
fn run_macos_capture_cancelable(mode: &str, cancel: NativeCancel) -> Result<Value, String> {
    run_macos_capture_cancelable_input(mode, cancel, None)
}
#[cfg(target_os = "macos")]
fn run_macos_capture_cancelable_input(
    mode: &str,
    cancel: NativeCancel,
    input: Option<&str>,
) -> Result<Value, String> {
    use std::sync::{atomic::Ordering, Arc, Condvar, Mutex};
    // Register before the watcher can cancel, so cancellation cannot get lost
    // while AppKit presentation is queued. Tokens isolate repeated screenshot and OCR requests.
    let operation = run("begin-native-capture", None)?
        .get("operationId")
        .and_then(Value::as_str)
        .filter(|id| id.len() == 36)
        .ok_or("NATIVE_PROTOCOL: Missing screenshot operation.")?
        .to_owned();
    let finished = Arc::new((Mutex::new(false), Condvar::new()));
    let watching = finished.clone();
    let cancellation = cancel.clone();
    let watched_operation = operation.clone();
    let watcher = std::thread::Builder::new()
        .name("screenshot-cancel".into())
        .spawn(move || {
            let (lock, cvar) = &*watching;
            let mut done = lock.lock().unwrap_or_else(|e| e.into_inner());
            while !*done {
                if cancellation.load(Ordering::SeqCst) {
                    // Cancellation is outside the serialized capture lock. Swift
                    // only flips this request's flag; its own main-thread session
                    // disposes panels/monitors, never another request's selector.
                    return run("cancel-native-capture", Some(&watched_operation)).map(|_| ());
                }
                let (guard, _) = cvar
                    .wait_timeout(done, std::time::Duration::from_millis(20))
                    .unwrap_or_else(|e| e.into_inner());
                done = guard;
            }
            Ok(())
        });
    let watcher = match watcher {
        Ok(watcher) => watcher,
        Err(_) => {
            let _ = run("end-native-capture", Some(&operation));
            return Err("CAPTURE: Could not start screenshot cancellation watcher.".into());
        }
    };
    let result = if cancelled(Some(&cancel)) {
        Err(NATIVE_CANCELLED.into())
    } else {
        if let Some(input) = input {
            (|| {
                let mut payload: Value =
                    serde_json::from_str(input).map_err(|_| "SCREENSHOT_GEOMETRY: 无效选区请求")?;
                payload["operationId"] = json!(operation);
                run(mode, Some(&payload.to_string()))
            })()
        } else {
            run(mode, Some(&operation))
        }
    };
    {
        let (lock, cvar) = &*finished;
        *lock.lock().unwrap_or_else(|e| e.into_inner()) = true;
        cvar.notify_all();
    }
    let cancellation_result = watcher
        .join()
        .map_err(|_| "CAPTURE: Screenshot cancellation watcher failed.");
    let cleanup = run("end-native-capture", Some(&operation));
    cancellation_result??;
    cleanup?;
    if cancelled(Some(&cancel)) {
        Err(NATIVE_CANCELLED.into())
    } else {
        result
    }
}

#[derive(Clone, Copy)]
pub struct NativeSourceSnapshot {
    #[cfg(target_os = "windows")]
    window: isize,
    #[cfg(target_os = "windows")]
    process: u32,
    #[cfg(target_os = "windows")]
    thread: u32,
    #[cfg(target_os = "windows")]
    focus: isize,
}
impl NativeSourceSnapshot {
    pub fn is_current(&self) -> bool {
        native_source_is_current(self)
    }
}
pub fn native_source_snapshot() -> Result<NativeSourceSnapshot, String> {
    #[cfg(target_os = "windows")]
    {
        native_process::source_snapshot()
    }
    #[cfg(not(target_os = "windows"))]
    {
        Ok(NativeSourceSnapshot {})
    }
}
pub fn native_source_is_current(expected: &NativeSourceSnapshot) -> bool {
    #[cfg(target_os = "windows")]
    {
        native_process::source_snapshot().is_ok_and(|now| {
            now.window == expected.window
                && now.process == expected.process
                && now.thread == expected.thread
                && now.focus == expected.focus
        })
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = expected;
        true
    }
}

pub fn selected_text() -> Result<String, String> {
    run_text("selected-text", None)
}

pub fn capture_ocr() -> Result<String, String> {
    run_text("capture-ocr", None)
}

/// Capture only. The caller chooses whether to submit this PNG to a configured
/// third-party OCR API; the native helper performs no upload or network request.
pub fn capture_image() -> Result<String, String> {
    image_response(run("capture-image", None)?)
}
fn image_response(mut result: Value) -> Result<String, String> {
    match result.get_mut("imageBase64").map(Value::take) {
        Some(Value::String(image))
            if !image.is_empty() && image.len() <= (8usize * 1024 * 1024).div_ceil(3) * 4 =>
        {
            Ok(image)
        }
        _ => Err(
            "NATIVE_PROTOCOL: Native helper returned an empty or oversized PNG imageBase64 field."
                .into(),
        ),
    }
}

pub fn clipboard_text() -> Result<String, String> {
    run_text("clipboard", None)
}

pub async fn detect_language(text: &str) -> Result<String, String> {
    if text.trim().is_empty() || text.chars().count() > 20_000 {
        return Err("语言检测的文本无效".into());
    }
    #[cfg(target_os = "macos")]
    {
        let text = text.to_owned();
        tauri::async_runtime::spawn_blocking(move || run_text("detect-language", Some(&text)))
            .await
            .map_err(|_| "本机语言检测未能完成".to_string())?
    }
    #[cfg(not(target_os = "macos"))]
    {
        crate::language_detection::fallback_language(text).ok_or_else(|| "无法确认原文语言".into())
    }
}

pub fn copy_text(text: &str) -> Result<(), String> {
    if text.len() > 2 * 1024 * 1024 {
        return Err("CLIPBOARD: Text exceeds the 2 MiB clipboard safety limit.".into());
    }
    run_text("copy", Some(text)).map(|_| ())
}

/// Query current/recent left/right button activity and pointer position without
/// hooks, event taps, input synthesis, or permission prompts. macOS supplements
/// current state with press counters; Windows uses best-effort recent-press bits.
/// The caller must discard the first sample whenever its window becomes visible.
/// Windows coordinates are
/// physical screen pixels. macOS coordinates are top-left global logical points:
/// multiply BOTH coordinates by this window's `scale_factor()` before comparing
/// against that window's Tauri `outer_position()` and `outer_size()` pixels.
#[cfg(target_os = "windows")]
pub fn pointer_state() -> Result<(bool, f64, f64), String> {
    #[repr(C)]
    struct Point {
        x: i32,
        y: i32,
    }
    #[link(name = "user32")]
    unsafe extern "system" {
        fn GetAsyncKeyState(key: i32) -> i16;
        fn GetCursorPos(point: *mut Point) -> i32;
    }
    let mut point = Point { x: 0, y: 0 };
    // SAFETY: User32 receives a valid writable POINT. Only the left/right mouse
    // button virtual keys are queried, and no input is generated or consumed.
    let down = unsafe {
        if GetCursorPos(&mut point) == 0 {
            return Err(format!(
                "POINTER_UNAVAILABLE: Cannot query the current desktop pointer: {}",
                std::io::Error::last_os_error()
            ));
        }
        // Query both keys on every call. The low "pressed since last query" bit
        // helps catch short clicks, but Windows documents that other processes
        // may consume it, so it cannot replace current-state polling.
        let left = GetAsyncKeyState(0x01) as u16;
        let right = GetAsyncKeyState(0x02) as u16;
        (left | right) & 0x8001 != 0
    };
    Ok((down, f64::from(point.x), f64::from(point.y)))
}

#[cfg(target_os = "macos")]
pub fn pointer_state() -> Result<(bool, f64, f64), String> {
    use std::ffi::c_void;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    static PREVIOUS_COUNTS: AtomicU64 = AtomicU64::new(0);
    static INITIALIZED: AtomicBool = AtomicBool::new(false);
    #[repr(C)]
    struct Point {
        x: f64,
        y: f64,
    }
    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGEventSourceButtonState(source: i32, button: u32) -> bool;
        fn CGEventSourceCounterForEventType(source: i32, event_type: u32) -> u32;
        fn CGEventCreate(source: *const c_void) -> *const c_void;
        fn CGEventGetLocation(event: *const c_void) -> Point;
    }
    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFRelease(object: *const c_void);
    }
    // SAFETY: A null source creates a read-only snapshot of current event state.
    // The retained event is released exactly once after reading its coordinates.
    // This never installs an event tap, posts an event, or asks for input access.
    let (down, point, counts) = unsafe {
        let event = CGEventCreate(std::ptr::null());
        if event.is_null() {
            return Err("POINTER_UNAVAILABLE: Cannot query the current desktop pointer.".into());
        }
        let point = CGEventGetLocation(event);
        CFRelease(event);
        let down = CGEventSourceButtonState(0, 0) || CGEventSourceButtonState(0, 1);
        let left = CGEventSourceCounterForEventType(0, 1);
        let right = CGEventSourceCounterForEventType(0, 3);
        (down, point, (u64::from(left) << 32) | u64::from(right))
    };
    if !point.x.is_finite() || !point.y.is_finite() {
        return Err("POINTER_UNAVAILABLE: Desktop pointer coordinates are not finite.".into());
    }
    // One visible-window watcher consumes these counters. Counts contain no
    // pointer coordinates or text, and are never logged or persisted. The first
    // process sample establishes a baseline; the caller also discards a sample
    // after each hidden-to-visible transition to ignore activity while hidden.
    let previous = PREVIOUS_COUNTS.swap(counts, Ordering::Relaxed);
    let initialized = INITIALIZED.swap(true, Ordering::Relaxed);
    Ok((
        down || (initialized && counts != previous),
        point.x,
        point.y,
    ))
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
pub fn pointer_state() -> Result<(bool, f64, f64), String> {
    Err("UNSUPPORTED_PLATFORM: Pointer state supports Windows and macOS.".into())
}

/// Restore popup stacking/space behavior without showing, ordering, activating,
/// focusing or moving the window. macOS callers must use the app main thread.
#[cfg(target_os = "windows")]
pub fn popup_has_native_foreground(window: &tauri::WebviewWindow) -> bool {
    window.hwnd().ok().is_some_and(|native| {
        !native.0.is_null() && crate::windows_visibility::foreground_is_owned(native.0 as isize)
    })
}

#[cfg(target_os = "windows")]
pub fn popup_foreground_is_external(window: &tauri::WebviewWindow) -> bool {
    window.hwnd().ok().is_some_and(|native| {
        !native.0.is_null() && crate::windows_visibility::foreground_is_external(native.0 as isize)
    })
}

#[cfg(target_os = "macos")]
pub fn ensure_popup_behavior(window: &tauri::WebviewWindow) -> Result<(), String> {
    use std::ffi::c_void;
    unsafe extern "C" {
        fn pthread_main_np() -> i32;
        fn echolingo_ensure_popup_behavior(window: *mut c_void) -> i32;
    }
    // SAFETY: This only checks the current thread, before obtaining AppKit's
    // borrowed NSWindow. The linked Swift ABI checks the thread again.
    if unsafe { pthread_main_np() } == 0 {
        return Err("WINDOW_THREAD: Popup behavior requires the application main thread.".into());
    }
    let native = window
        .ns_window()
        .map_err(|_| "WINDOW_HANDLE: Native macOS window is unavailable.")?;
    if native.is_null() {
        return Err("WINDOW_HANDLE: Native macOS window is unavailable.".into());
    }
    // SAFETY: Tauri owns this valid NSWindow and the main thread was verified.
    match unsafe { echolingo_ensure_popup_behavior(native) } {
        0 => Ok(()),
        -1 => Err("WINDOW_THREAD: Popup behavior requires the application main thread.".into()),
        -2 => Err("WINDOW_HANDLE: Native macOS window is unavailable.".into()),
        _ => Err("WINDOW_BEHAVIOR: Cannot restore floating popup behavior.".into()),
    }
}

#[cfg(target_os = "windows")]
pub fn ensure_popup_behavior(window: &tauri::WebviewWindow) -> Result<(), String> {
    set_topmost_without_activation(window, true)
}

/// Raw-passively-shown windows intentionally bypass Tao's visibility cache.
/// Changing toolkit style flags on them can hide the actual visible HWND.
/// Change only native z-order, without showing, hiding, moving or focusing it.
#[cfg(target_os = "windows")]
pub fn set_topmost_without_activation(
    window: &tauri::WebviewWindow,
    topmost: bool,
) -> Result<(), String> {
    use std::ffi::c_void;
    #[link(name = "user32")]
    unsafe extern "system" {
        fn SetWindowPos(
            window: *mut c_void,
            insert_after: *mut c_void,
            x: i32,
            y: i32,
            width: i32,
            height: i32,
            flags: u32,
        ) -> i32;
    }
    let native = window
        .hwnd()
        .map_err(|_| "WINDOW_HANDLE: Native Windows window is unavailable.")?
        .0;
    if native.is_null() {
        return Err("WINDOW_HANDLE: Native Windows window is unavailable.".into());
    }
    // SAFETY: Tauri owns the HWND. TOPMOST/NOTOPMOST changes stacking only; NOMOVE,
    // NOSIZE and NOACTIVATE preserve geometry and the foreground application.
    // In particular, SHOWWINDOW is absent so hidden windows remain hidden.
    if unsafe {
        SetWindowPos(
            native,
            (if topmost { -1isize } else { -2isize }) as *mut c_void,
            0,
            0,
            0,
            0,
            0x01 | 0x02 | 0x10,
        )
    } == 0
    {
        return Err("WINDOW_BEHAVIOR: Cannot restore floating popup behavior.".into());
    }
    Ok(())
}

/// Walk the first-child chain and stop before a cycle. Kept as a pure policy
/// test; production input focus uses WebView2 MoveFocus instead of SetFocus
/// on an arbitrary descendant, which drops Unicode keystrokes.
#[cfg(test)]
pub(crate) fn keyboard_focus_target<T: Copy + Eq>(
    root: T,
    mut first_child: impl FnMut(T) -> Option<T>,
) -> T {
    let mut current = root;
    let mut previous = None;
    for _ in 0..8 {
        match first_child(current) {
            Some(child) if Some(child) != previous && child != current => {
                previous = Some(current);
                current = child;
            }
            _ => break,
        }
    }
    current
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
pub fn ensure_popup_behavior(_window: &tauri::WebviewWindow) -> Result<(), String> {
    Err("UNSUPPORTED_PLATFORM: Popup behavior supports Windows and macOS.".into())
}

/// Show a floating window while keeping the source application active. The
/// caller MUST invoke this on Tauri's main thread. Do not call `window.show()`
/// first: Tao's macOS implementation makes that window key when showing it.
#[cfg(target_os = "macos")]
pub fn show_without_activation(window: &tauri::WebviewWindow) -> Result<(), String> {
    use std::ffi::{c_char, c_void};
    unsafe extern "C" {
        fn pthread_main_np() -> i32;
    }
    #[link(name = "objc")]
    unsafe extern "C" {
        fn sel_registerName(name: *const c_char) -> *const c_void;
        // Typed for NSWindow::orderFrontRegardless, whose signature is void(id, SEL).
        fn objc_msgSend(receiver: *mut c_void, selector: *const c_void);
    }
    // SAFETY: pthread_main_np only reads the current thread identity.
    if unsafe { pthread_main_np() } == 0 {
        return Err(
            "WINDOW_THREAD: Show the floating window on the application main thread.".into(),
        );
    }
    let native = window
        .ns_window()
        .map_err(|error| format!("WINDOW_HANDLE: {error}"))?;
    if native.is_null() {
        return Err("WINDOW_HANDLE: Native macOS window is unavailable.".into());
    }
    // SAFETY: Tauri owns this valid NSWindow. The selector has no arguments or
    // return value, and AppKit is called on the verified main thread. Ordering
    // does not make the window key/main or activate NSApplication.
    unsafe {
        let selector = sel_registerName(c"orderFrontRegardless".as_ptr());
        objc_msgSend(native, selector);
    }
    Ok(())
}

#[cfg(target_os = "windows")]
pub fn show_without_activation(window: &tauri::WebviewWindow) -> Result<(), String> {
    use std::ffi::c_void;
    #[link(name = "user32")]
    unsafe extern "system" {
        fn ShowWindow(window: *mut c_void, command: i32) -> i32;
        fn SetWindowPos(
            window: *mut c_void,
            insert_after: *mut c_void,
            x: i32,
            y: i32,
            width: i32,
            height: i32,
            flags: u32,
        ) -> i32;
    }
    let native = window
        .hwnd()
        .map_err(|error| format!("WINDOW_HANDLE: {error}"))?
        .0;
    if native.is_null() {
        return Err("WINDOW_HANDLE: Native Windows window is unavailable.".into());
    }
    // The translation popup has already been sized by fit_window. Reveal that
    // exact frame in one operation rather than asking ShowWindow to apply a
    // startup or prior show state. Other passive windows keep their own path.
    // SAFETY: Tauri owns the HWND; the flags preserve geometry and foreground.
    let positioned = unsafe {
        if window.label() != "main" {
            ShowWindow(native, 4);
        }
        SetWindowPos(
            native,
            -1isize as *mut c_void,
            0,
            0,
            0,
            0,
            0x01 | 0x02 | 0x10 | 0x40,
        )
    };
    if positioned == 0 {
        return Err(format!(
            "WINDOW_SHOW: Cannot show floating window without activation: {}",
            std::io::Error::last_os_error()
        ));
    }
    Ok(())
}

/// Keep Tao's visibility bookkeeping and the actual native window in sync.
/// A passive Windows show bypasses Tao's VISIBLE flag, so its hide alone can
/// return successfully without changing the HWND. Never show or focus here.
#[cfg(target_os = "windows")]
pub fn hide_window(window: &tauri::Window) -> Result<(), String> {
    use std::ffi::c_void;
    #[link(name = "user32")]
    unsafe extern "system" {
        fn ShowWindow(window: *mut c_void, command: i32) -> i32;
        fn IsWindowVisible(window: *mut c_void) -> i32;
    }
    // Update the runtime's cache first, even if the native window was shown by
    // SW_SHOWNOACTIVATE while Tao still considered it hidden.
    let cached_hide = window.hide().map_err(|_| "无法隐藏窗口".to_owned());
    let native = window
        .hwnd()
        .map_err(|_| "WINDOW_HANDLE: Native Windows window is unavailable.".to_owned())?
        .0;
    if native.is_null() {
        return Err("WINDOW_HANDLE: Native Windows window is unavailable.".into());
    }
    finish_window_hide(
        cached_hide,
        || {
            // SAFETY: Tauri owns the HWND. SW_HIDE only hides it. ShowWindow's
            // return value reports previous visibility, not operation success.
            unsafe {
                ShowWindow(native, 0);
            }
        },
        || unsafe { IsWindowVisible(native) != 0 },
    )
}

#[cfg(not(target_os = "windows"))]
pub fn hide_window(window: &tauri::Window) -> Result<(), String> {
    window.hide().map_err(|_| "无法隐藏窗口".to_owned())
}

/// WebviewWindow exposes its owning Window through AsRef<Webview>. Keep one
/// actual hide implementation for this adapter and CloseRequested's Window.
pub fn hide_webview_window(window: &tauri::WebviewWindow) -> Result<(), String> {
    let webview: &tauri::Webview = window.as_ref();
    hide_window(&webview.window())
}

#[cfg(any(target_os = "windows", test))]
fn finish_window_hide(
    cached_hide: Result<(), String>,
    native_hide: impl FnOnce(),
    native_visible: impl FnOnce() -> bool,
) -> Result<(), String> {
    // A cached no-op or dispatch error must not skip the native hide attempt.
    native_hide();
    if native_visible() {
        return Err("WINDOW_HIDE: 隐藏后窗口仍然可见，请重试。".into());
    }
    cached_hide
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
pub fn show_without_activation(_window: &tauri::WebviewWindow) -> Result<(), String> {
    Err("UNSUPPORTED_PLATFORM: Nonactivating windows support Windows and macOS.".into())
}

pub fn diagnostics() -> Value {
    let value = match run("diagnostics", None) {
        Ok(result) => result.get("diagnostics").cloned().unwrap_or(result),
        Err(error) => {
            json!({ "platform": std::env::consts::OS, "available": false, "error": error })
        }
    };
    #[cfg(target_os = "windows")]
    {
        let mut value = value;
        value["captureExclusion"] = capture_exclusion::last_diagnostics();
        value["lastCaptureHealth"] = windows_capture_health()
            .lock()
            .map(|v| v.clone())
            .unwrap_or(Value::Null);
        value["lastSelectionHealth"] = selection_diagnostics().unwrap_or(Value::Null);
        value
    }
    #[cfg(not(target_os = "windows"))]
    value
}

#[cfg(target_os = "windows")]
fn windows_capture_health() -> &'static std::sync::Mutex<Value> {
    static HEALTH: std::sync::OnceLock<std::sync::Mutex<Value>> = std::sync::OnceLock::new();
    HEALTH.get_or_init(|| std::sync::Mutex::new(Value::Null))
}

#[cfg(any(target_os = "windows", test))]
#[derive(Clone, Copy)]
pub struct SelectionAttempt(u64);

#[cfg(any(target_os = "windows", test))]
#[derive(Default)]
struct SelectionHealth {
    generation: u64,
    value: Value,
}
#[cfg(any(target_os = "windows", test))]
impl SelectionHealth {
    fn begin(&mut self, strategy: crate::model::WindowsSelectionStrategy) -> SelectionAttempt {
        self.generation = self.generation.wrapping_add(1);
        self.value = json!({
            "attemptId": self.generation, "attemptPhase": 1,
            "attemptStartedAtUnixMs": selection_diagnostic_time(),
            "nativeBoundaryStage": 0,
            "configuredCopyStrategy": u64::from(strategy == crate::model::WindowsSelectionStrategy::Copy),
            "helperResponseReceived": 0
        });
        SelectionAttempt(self.generation)
    }
    fn update(&mut self, attempt: SelectionAttempt, fields: Value) {
        if attempt.0 == self.generation {
            if let (Some(current), Some(fields)) = (self.value.as_object_mut(), fields.as_object())
            {
                current.extend(fields.clone());
            }
        }
    }
}
#[cfg(target_os = "windows")]
fn windows_selection_health() -> &'static std::sync::Mutex<SelectionHealth> {
    static HEALTH: std::sync::OnceLock<std::sync::Mutex<SelectionHealth>> =
        std::sync::OnceLock::new();
    HEALTH.get_or_init(|| std::sync::Mutex::new(SelectionHealth::default()))
}
#[cfg(target_os = "windows")]
pub fn begin_selection_attempt(
    strategy: crate::model::WindowsSelectionStrategy,
) -> SelectionAttempt {
    windows_selection_health()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .begin(strategy)
}
#[cfg(target_os = "windows")]
pub fn update_selection_attempt(
    attempt: SelectionAttempt,
    phase: u64,
    ok: bool,
    nonempty: bool,
    error: Option<&str>,
) {
    update_selection_health(
        attempt,
        json!({
            "attemptPhase": phase, "actionResultOk": u64::from(ok),
            "actionResultNonempty": u64::from(nonempty),
            "actionErrorKind": selection_error_kind(error),
            "attemptFinishedAtUnixMs": selection_diagnostic_time(),
        }),
    );
}

#[cfg(any(target_os = "windows", test))]
fn selection_diagnostic_time() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|value| value.as_millis().min(u128::from(u64::MAX)) as u64)
        .unwrap_or(0)
}

// Only numeric categories leave the process. Never copy an error message,
// source text, application name, window handle or clipboard data into health.
#[cfg(any(target_os = "windows", test))]
fn selection_error_kind(error: Option<&str>) -> u64 {
    match error {
        None => 0,
        Some(error) if error.starts_with("CANCELLED:") => 1,
        Some(error) if error.starts_with("COPY_NO_UPDATE:") => 9,
        Some(error) if error.starts_with("NO_SELECTION:") || error.starts_with("SELECTION:") => 2,
        Some(error) if error.starts_with("NATIVE_START:") => 3,
        Some(error) if error.starts_with("NATIVE_PROTOCOL:") => 4,
        Some(error) if error.starts_with("NATIVE_WAIT:") => 5,
        Some(error) if error.starts_with("NATIVE_TIMEOUT:") => 6,
        Some(error) if error.starts_with("CLIPBOARD_") => 7,
        Some(_) => 8,
    }
}

#[cfg(target_os = "windows")]
pub fn record_selection_source(
    attempt: SelectionAttempt,
    snapshot_ok: bool,
    current: Option<bool>,
) {
    update_selection_health(
        attempt,
        json!({
            "sourceSnapshotOutcome": if snapshot_ok { 1 } else { 2 },
            "sourceCurrentAtWorker": current.map_or(0, |current| if current { 1 } else { 2 }),
        }),
    );
}
#[cfg(target_os = "windows")]
fn update_selection_health(attempt: SelectionAttempt, fields: Value) {
    if let Ok(mut health) = windows_selection_health().lock() {
        health.update(attempt, fields);
    }
}

#[cfg(any(target_os = "windows", test))]
const SELECTION_HEALTH_MAX: u64 = 10_000_000;

#[cfg(any(target_os = "windows", test))]
fn bounded_selection_health(value: &Value) -> Value {
    const SUFFIXES: &[&str] = &[
        "Stage",
        "Depth",
        "IdentityCompared",
        "IdentityEqual",
        "RootWalkReason",
        "ExceptionKind",
        "Milliseconds",
    ];
    let mut safe = serde_json::Map::new();
    let mut retain = |field: &str| {
        if let Some(number) = value
            .get(field)
            .and_then(Value::as_u64)
            .filter(|number| *number <= SELECTION_HEALTH_MAX)
        {
            safe.insert(field.to_owned(), json!(number));
        }
    };
    retain("selectionQueryCount");
    for field in [
        "copyStrategy",
        "copyPhase",
        "copyNativeContextValid",
        "copyNativeContextChecks",
        "copyNativeGuardReason",
        "copyNativeInvalidReason",
        "copyNativeGtiSucceeded",
        "copyNativeGtiFlags",
        "copyNativeFocusPresent",
        "copyNativeFocusProcessMatchesForeground",
        "copyNativeFocusRootMatchesForeground",
        "copyNativeActivePresent",
        "copyNativeActiveRootMatchesForeground",
        "copyNativeEditable",
        "copyNativeProtection",
        "copyNativeSelectionKnown",
        "copyNativeSelectionNonempty",
        "copyProtectionProbe",
        "copyProtectionProbeMilliseconds",
        "copyProtectionUnknown",
        "copySnapshotOutcome",
        "copySnapshotStage",
        "copySnapshotFailureKind",
        "copySnapshotFormatKind",
        "copySnapshotFormatCount",
        "copySnapshotFormatsSaved",
        "copySnapshotEmptyMarkers",
        "copyDispatchInserted",
        "copyOwnInputObserved",
        "copyOwnerOutcome",
        "copyClipboardRestored",
        "copyTerminalReason",
        "copyClipboardOutcome",
        "copyWaitElapsedMilliseconds",
        "copyHtmlProbeEnabled",
        "copyHtmlSnapshotOlePresent",
        "copyHtmlSnapshotOleChars",
        "copyHtmlSnapshotEqual",
        "copyHtmlRestoreEqual",
        "copyHtmlSnapshotError",
        "copyHtmlSnapshotSeedVerified",
        "copyHtmlSnapshotPresent",
        "copyHtmlSnapshotAllocatedBytes",
        "copyHtmlSnapshotPayloadBytes",
        "copyHtmlSnapshotSequenceChanged",
        "copyHtmlRestoreError",
        "copyHtmlRestoreSeedVerified",
        "copyHtmlRestorePresent",
        "copyHtmlRestoreAllocatedBytes",
        "copyHtmlRestorePayloadBytes",
        "copyHtmlRestoreSequenceChanged",
        "copyUnicodeProbeEnabled",
        "copyUnicodeSnapshotOlePresent",
        "copyUnicodeSnapshotOleChars",
        "copyUnicodeSnapshotEqual",
        "copyUnicodeRestoreEqual",
        "copyUnicodeSnapshotError",
        "copyUnicodeSnapshotSeedVerified",
        "copyUnicodeSnapshotPresent",
        "copyUnicodeSnapshotAllocatedBytes",
        "copyUnicodeSnapshotPayloadBytes",
        "copyUnicodeSnapshotSequenceChanged",
        "copyUnicodeRestoreError",
        "copyUnicodeRestoreSeedVerified",
        "copyUnicodeRestorePresent",
        "copyUnicodeRestoreAllocatedBytes",
        "copyUnicodeRestorePayloadBytes",
        "copyUnicodeRestoreSequenceChanged",
        "copyRtfProbeEnabled",
        "copyRtfSnapshotOlePresent",
        "copyRtfSnapshotOleChars",
        "copyRtfSnapshotEqual",
        "copyRtfRestoreEqual",
        "copyRtfSnapshotError",
        "copyRtfSnapshotSeedVerified",
        "copyRtfSnapshotPresent",
        "copyRtfSnapshotAllocatedBytes",
        "copyRtfSnapshotPayloadBytes",
        "copyRtfSnapshotSequenceChanged",
        "copyRtfRestoreError",
        "copyRtfRestoreSeedVerified",
        "copyRtfRestorePresent",
        "copyRtfRestoreAllocatedBytes",
        "copyRtfRestorePayloadBytes",
        "copyRtfRestoreSequenceChanged",
    ] {
        retain(field);
    }
    for index in 1..=16 {
        for suffix in SUFFIXES {
            retain(&format!("selectionQuery{index}{suffix}"));
        }
    }
    Value::Object(safe)
}

#[cfg(any(target_os = "windows", test))]
fn selection_health_from_reply(
    reply: &Value,
    elapsed_milliseconds: u64,
    cancellation_requested: bool,
    cancellation_signalled: bool,
    cancellation_signal_failed: bool,
) -> Value {
    let mut safe = bounded_selection_health(&reply["captureHealth"]);
    // These fields describe our process boundary, never untrusted helper data.
    safe["helperResponseReceived"] = json!(u64::from(reply.is_object()));
    safe["helperElapsedMilliseconds"] = json!(elapsed_milliseconds.min(SELECTION_HEALTH_MAX));
    safe["cancellationRequested"] = json!(u64::from(cancellation_requested));
    safe["cancellationSignalled"] = json!(u64::from(cancellation_signalled));
    safe["cancellationSignalFailed"] = json!(u64::from(cancellation_signal_failed));
    safe
}

#[cfg(any(target_os = "windows", test))]
fn bounded_capture_health(value: &Value) -> Value {
    const FIELDS: &[&str] = &[
        "displayWindowDpiNotificationsVerified",
        "displayMismatchIndex",
        "displayDeviceChanged",
        "displayBeforeWidth",
        "displayBeforeHeight",
        "displayAfterWidth",
        "displayAfterHeight",
        "displayBeforeMonitorDpi",
        "displayAfterMonitorDpi",
        "displayInvalidationReason",
        "displayInvalidationPhase",
        "displayExpectedDpi",
        "displayObservedDpi",
        "displayAwareness",
        "displayCount",
        "displayObservedCount",
        "displayObservedAwareness",
        "assembliesLoadedMilliseconds",
        "nativeTypesReadyMilliseconds",
        "firstBordersVisibleMilliseconds",
        "firstPickerFrameCompleteMilliseconds",
        "hookMouseDowns",
        "hookMouseUps",
        "hookMouseMoves",
        "hookEscapeDowns",
        "hookEscapeUps",
        "moveWakesPosted",
        "movePostFailures",
        "uiPhase",
        "inputArmed",
        "leftSwallowed",
        "physicalLeftDown",
        "dragging",
        "knownPointer",
        "desktopMatched",
        "mismatchKind",
        "hookRunningAfterStop",
        "hookEscapeReleaseUnconfirmed",
        "inputBackend",
        "mouseHookInstalled",
        "inputPlaneDowns",
        "inputPlaneUps",
        "inputPlaneMoves",
        "inputPlaneCount",
        "inputPlaneVisibleCount",
        "inputPlaneRemainingAfterCleanup",
        "inputPlaneFallbackUsed",
        "releaseToPngMilliseconds",
        "releaseToCleanupMilliseconds",
        "releaseToReplyMilliseconds",
        "ocrDurationMilliseconds",
        "nativeCaptureBackend",
        "inputWindowCancellationMessage",
        "inputWindowCancellationPhase",
        "decorativeCancellationNotificationsIgnored",
        "nativeHostReady",
        "nativeHostArmed",
        "nativeHostDowns",
        "nativeHostUps",
        "nativeHostMoves",
        "nativeHostStopped",
        "nativeDeferredCapture",
        "nativeHostFailed",
    ];
    let mut safe = serde_json::Map::new();
    for field in FIELDS {
        if let Some(number) = value.get(field).and_then(Value::as_u64) {
            safe.insert((*field).to_owned(), json!(number));
        }
    }
    // Frame metrics have a deliberately tighter schema than the legacy capture
    // counters. Enforce it at the helper boundary, not only at their producer.
    for field in [
        "captureFrameCount",
        "captureDraggingFrameCount",
        "captureFrameStartGapMillisecondsMax",
        "captureFrameRenderMillisecondsTotal",
        "captureFrameRenderMillisecondsMax",
        "magnifierRenderMillisecondsTotal",
        "magnifierRenderMillisecondsMax",
        "magnifierSampleMillisecondsTotal",
        "magnifierSampleMillisecondsMax",
        "magnifierComposeMillisecondsTotal",
        "magnifierComposeMillisecondsMax",
        "magnifierPresentMillisecondsTotal",
        "magnifierPresentMillisecondsMax",
        "magnifierClearMillisecondsTotal",
        "magnifierClearMillisecondsMax",
        "magnifierGetDcMillisecondsTotal",
        "magnifierGetDcMillisecondsMax",
        "magnifierBitBltMillisecondsTotal",
        "magnifierBitBltMillisecondsMax",
        "magnifierReleaseDcMillisecondsTotal",
        "magnifierReleaseDcMillisecondsMax",
        "magnifierSampleFlushMillisecondsTotal",
        "magnifierSampleFlushMillisecondsMax",
        "magnifierSampleCompleted",
        "magnifierStaleFrames",
        "magnifierFrameAgeMillisecondsMax",
        "magnifierSampleThreadStopped",
    ] {
        if let Some(number) = value
            .get(field)
            .and_then(Value::as_u64)
            .filter(|number| *number <= 10_000_000)
        {
            safe.insert(field.to_owned(), json!(number));
        }
    }
    for field in [
        "displayBeforeX",
        "displayBeforeY",
        "displayAfterX",
        "displayAfterY",
    ] {
        if let Some(number) = value
            .get(field)
            .and_then(Value::as_i64)
            .filter(|n| i32::try_from(*n).is_ok())
        {
            safe.insert(field.to_owned(), json!(number));
        }
    }
    Value::Object(safe)
}

/// Snapshot only: never starts a helper, takes pixels or changes input ownership.
#[cfg(target_os = "windows")]
pub fn capture_diagnostics() -> Result<Value, String> {
    let mut snapshot = windows_capture_health()
        .lock()
        .map(|health| health.clone())
        .map_err(|_| "CAPTURE_DIAGNOSTICS: Capture metadata is unavailable.".to_string())?;
    if !snapshot.is_object() {
        snapshot = json!({});
    }
    for (field, value) in [
        "currentHostSessionReserved",
        "currentHostOwnedButtons",
        "currentHostSessionClosing",
        "currentHostEndRequested",
    ]
    .into_iter()
    .zip(crate::windows_capture_input::diagnostic_state())
    {
        snapshot[field] = json!(value);
    }
    Ok(snapshot)
}

#[cfg(target_os = "windows")]
fn record_capture_host_state(health: &mut Value) {
    for (field, value) in [
        "hostSessionReserved",
        "hostOwnedButtons",
        "hostSessionClosing",
        "hostEndRequested",
    ]
    .into_iter()
    .zip(crate::windows_capture_input::diagnostic_state())
    {
        health[field] = json!(value);
    }
}

/// Read the bounded metadata of the last selected-text attempt in this process.
/// This does not capture text, query other applications or request permissions.
#[cfg(target_os = "macos")]
pub fn selection_diagnostics() -> Result<Value, String> {
    run("selection-diagnostics", None)?
        .get("diagnostics")
        .filter(|value| value.is_object())
        .cloned()
        .ok_or_else(|| "NATIVE_PROTOCOL: Missing selection diagnostics.".into())
}

#[cfg(target_os = "windows")]
pub fn selection_diagnostics() -> Result<Value, String> {
    Ok(windows_selection_health()
        .lock()
        .map(|health| health.value.clone())
        .unwrap_or(Value::Null))
}

/// A read-only preflight. This never requests a permission or opens Settings.
/// On macOS the Swift library executes inside this app, giving TCC one app
/// identity rather than a second executable materialized in the user cache.
pub fn permission_status() -> Result<Value, String> {
    #[cfg(target_os = "macos")]
    {
        return run("permissions", None)?
            .get("permissions")
            .filter(|value| value.is_object())
            .cloned()
            .ok_or_else(|| "NATIVE_PROTOCOL: Missing native permission status.".into());
    }
    #[cfg(not(target_os = "macos"))]
    Ok(json!({
        "platform": std::env::consts::OS,
        "supported": false,
        "identity": "system-native",
        "runningBundledApp": false,
        "bundleIdentifier": "",
        "processId": std::process::id(),
        "accessibilityGranted": cfg!(target_os = "windows"),
        "screenCaptureGranted": cfg!(target_os = "windows")
    }))
}

fn validate_permission_kind(kind: &str) -> Result<(), String> {
    match kind {
        "accessibility" | "screenCapture" => Ok(()),
        _ => Err("PERMISSION_KIND: 不支持的权限类型。".into()),
    }
}

/// Call only for an explicit user action in Settings, never from a hotkey or
/// startup. macOS schedules the actual system permission request on main.
pub fn request_permission(kind: &str) -> Result<Value, String> {
    validate_permission_kind(kind)?;
    #[cfg(target_os = "macos")]
    {
        return run(&format!("request-{kind}"), None)?
            .get("permissions")
            .filter(|value| value.is_object())
            .cloned()
            .ok_or_else(|| "NATIVE_PROTOCOL: Missing native permission status.".into());
    }
    #[cfg(not(target_os = "macos"))]
    Err("PERMISSION_UNSUPPORTED: 此平台不需要 macOS 隐私授权。".into())
}

/// Open only one of two fixed privacy panes. No arbitrary URL is accepted.
pub fn open_permission_settings(kind: &str) -> Result<(), String> {
    validate_permission_kind(kind)?;
    #[cfg(target_os = "macos")]
    {
        return run(&format!("open-settings-{kind}"), None).map(|_| ());
    }
    #[cfg(not(target_os = "macos"))]
    Err("PERMISSION_UNSUPPORTED: 此平台不需要 macOS 隐私授权。".into())
}

fn system_translation_input(
    source: &str,
    target: &str,
    text: Option<&str>,
) -> Result<String, String> {
    let language = |value: &str| {
        !value.is_empty()
            && value.len() <= 40
            && value
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'-')
    };
    if !language(source) || !language(target) || target == "auto" {
        return Err("系统翻译的语言参数无效".into());
    }
    if text.is_some_and(|text| text.trim().is_empty() || text.chars().count() > 20_000) {
        return Err("系统翻译需要 1–20,000 字符的文本".into());
    }
    serde_json::to_string(&json!({"source":source,"target":target,"text":text}))
        .map_err(|_| "无法准备系统翻译参数".into())
}

pub fn system_translation_status(source: &str, target: &str) -> Result<Value, String> {
    let input = system_translation_input(source, target, None)?;
    #[cfg(target_os = "macos")]
    {
        let result = run("system-translation-status", Some(&input))?;
        let mut status = result
            .get("systemTranslation")
            .filter(|v| v.is_object())
            .cloned()
            .ok_or_else(|| "NATIVE_PROTOCOL: 系统翻译状态不可用。".to_string())?;
        status["ready"] = json!(status
            .get("available")
            .and_then(Value::as_bool)
            .unwrap_or(false));
        Ok(status)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = input;
        Ok(json!({
            "platform":std::env::consts::OS,"supported":false,"ready":false,
            "requiresSetup":false,"status":"unsupported",
            "message":"此系统暂无通用系统翻译接口。Windows 安装包可使用“本机离线翻译”进行中英互译，也可配置自己的 API。"
        }))
    }
}

/// Explicit Settings action only. This may show Apple's language-download UI;
/// translation/hotkeys/status checks never invoke it.
pub fn prepare_system_translation(source: &str, target: &str) -> Result<Value, String> {
    let input = system_translation_input(source, target, None)?;
    #[cfg(target_os = "macos")]
    {
        run("prepare-system-translation", Some(&input))?;
        system_translation_status(source, target)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = input;
        Err("此平台尚不支持系统文本翻译，请配置翻译 API".into())
    }
}

pub async fn system_translate(text: &str, source: &str, target: &str) -> Result<String, String> {
    let input = system_translation_input(source, target, Some(text))?;
    #[cfg(target_os = "macos")]
    {
        use std::sync::{
            atomic::{AtomicBool, AtomicU64, Ordering},
            Arc, OnceLock,
        };
        static SERIAL: OnceLock<Arc<tokio::sync::Semaphore>> = OnceLock::new();
        static NEXT: AtomicU64 = AtomicU64::new(0);
        // Keep capacity in the blocking worker even if its JoinHandle is dropped.
        let permit = crate::system_translation_gate::acquire(
            SERIAL
                .get_or_init(|| Arc::new(tokio::sync::Semaphore::new(1)))
                .clone(),
            std::time::Duration::from_millis(1500),
        )
        .await?;
        let operation_id = format!(
            "rust-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        );
        let mut input: Value = serde_json::from_str(&input).map_err(|_| "系统翻译参数无效")?;
        input["operationId"] = json!(operation_id);
        let input = input.to_string();
        let mut cancellation = SystemTranslationCancellation {
            operation_id,
            cancelled: Arc::new(AtomicBool::new(false)),
            finished: false,
        };
        let cancelled = cancellation.cancelled.clone();
        let result = tauri::async_runtime::spawn_blocking(move || {
            let _permit = permit;
            if cancelled.load(Ordering::Acquire) {
                return Err("SYSTEM_TRANSLATION_CANCELLED: 已取消系统翻译。".into());
            }
            run_text("system-translate", Some(&input))
        })
        .await
        .map_err(|_| "系统翻译任务未能完成".to_string())?;
        cancellation.finished = true;
        result.and_then(|result| {
            if result.trim().is_empty() || result.len() > 2 * 1024 * 1024 {
                Err("系统翻译返回的译文为空或超过大小上限".into())
            } else {
                Ok(result)
            }
        })
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = input;
        Err("此平台尚不支持系统文本翻译，请在设置中配置翻译 API".into())
    }
}

#[cfg(target_os = "macos")]
struct SystemTranslationCancellation {
    operation_id: String,
    cancelled: std::sync::Arc<std::sync::atomic::AtomicBool>,
    finished: bool,
}

#[cfg(target_os = "macos")]
impl Drop for SystemTranslationCancellation {
    fn drop(&mut self) {
        if !self.finished {
            self.cancelled
                .store(true, std::sync::atomic::Ordering::Release);
            // Fast C ABI cancellation of this Swift Task only; no source text,
            // AppKit dispatch, prompt, keychain access or waiting.
            let input = json!({"operationId":self.operation_id}).to_string();
            let _ = run("cancel-system-translation", Some(&input));
        }
    }
}

fn run_text(mode: &str, input: Option<&str>) -> Result<String, String> {
    let result = run(mode, input)?;
    result
        .get("text")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| "NATIVE_PROTOCOL: Native helper returned no text field.".into())
}

fn parse_response(bytes: &[u8], successful: bool) -> Result<Value, String> {
    let value: Value = serde_json::from_slice(bytes)
        .map_err(|_| "NATIVE_PROTOCOL: Native helper returned invalid JSON. Check the platform prerequisites in docs/native-testing.md.".to_string())?;
    if value.get("ok").and_then(Value::as_bool) == Some(true) && successful {
        return Ok(value);
    }
    Err(value
        .get("error")
        .and_then(Value::as_str)
        .unwrap_or("NATIVE: The native operation failed.")
        .to_owned())
}

#[cfg(any(target_os = "windows", test))]
fn native_forced_stop_error(mode: &str, reason: &str) -> String {
    if mode == "selected-text" {
        format!("CLIPBOARD_RESTORE_SKIPPED: Selection helper was forcibly stopped before its cleanup could be confirmed. Current clipboard contents were preserved; restoration is uncertain. {reason}")
    } else {
        reason.to_owned()
    }
}

#[cfg(target_os = "windows")]
fn run(mode: &str, input: Option<&str>) -> Result<Value, String> {
    run_windows(mode, input, None)
}
#[cfg(target_os = "windows")]
fn run_windows(
    mode: &str,
    input: Option<&str>,
    cancel: Option<NativeCancel>,
) -> Result<Value, String> {
    if mode == "capture-ocr" && rust_capture_enabled() {
        use base64::Engine;
        let cancellation = cancel
            .clone()
            .unwrap_or_else(|| std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)));
        let image = image_response(run_windows_selection(
            "capture-image",
            None,
            Some(cancellation.clone()),
            crate::model::WindowsSelectionStrategy::Auto,
            None,
        )?)?;
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(image)
            .map_err(|_| "NATIVE_PROTOCOL: Invalid native PNG encoding.".to_owned())?;
        let text = crate::windows_ocr::recognize_png(&bytes, cancellation)?;
        return Ok(json!({"ok":true,"text":text,"nativeBackend":"rust-win32-winrt"}));
    }
    run_windows_selection(
        mode,
        input,
        cancel,
        crate::model::WindowsSelectionStrategy::Auto,
        None,
    )
}
#[cfg(target_os = "windows")]
fn run_windows_selection(
    mode: &str,
    input: Option<&str>,
    cancel: Option<NativeCancel>,
    strategy: crate::model::WindowsSelectionStrategy,
    attempt: Option<SelectionAttempt>,
) -> Result<Value, String> {
    use std::io::{Read, Write};
    use std::process::Stdio;
    use std::time::{Duration, Instant};

    static CAPTURE_ATTEMPT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let started = Instant::now();
    let capture = matches!(
        mode,
        "capture-ocr"
            | "capture-image"
            | "capture-screenshot"
            | "select-screenshot"
            | "capture-selected-region"
    );
    let capture_attempt =
        capture.then(|| CAPTURE_ATTEMPT.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1);
    let selection = mode == "selected-text";
    let attempt = selection.then(|| attempt.unwrap_or_else(|| begin_selection_attempt(strategy)));
    let stage = |stage| {
        if let Some(attempt) = attempt {
            update_selection_health(attempt, json!({"nativeBoundaryStage": stage}));
        }
    };
    stage(1);
    if capture {
        if let Ok(mut health) = windows_capture_health().lock() {
            *health = json!({"helperResponseReceived": 0, "attemptId": capture_attempt, "attemptStage": 1});
        }
    }

    if cancelled(cancel.as_ref()) {
        return Err(NATIVE_CANCELLED.into());
    }
    let source = if mode == "selected-text" {
        Some(native_source_snapshot()?)
    } else {
        None
    };
    stage(2);
    if capture || mode == "selected-text" {
        let available = crate::windows_capture_input::wait_available(|| cancelled(cancel.as_ref()));
        if capture {
            if let Ok(mut health) = windows_capture_health().lock() {
                record_capture_host_state(&mut health);
            }
        }
        available?;
    }
    stage(3);
    let input_available_ms = started.elapsed().as_millis() as u64;
    if capture {
        if let Ok(mut health) = windows_capture_health().lock() {
            health["inputAvailableMilliseconds"] = json!(input_available_ms);
            health["attemptStage"] = json!(2);
        }
    }
    let mut command = native_command(mode)?;
    if selection {
        command.args(["-SelectionStrategy", strategy.native_argument()]);
    }
    let mut cancellation = if cancel.is_some()
        || (capture && (rust_capture_enabled() || mode == "capture-screenshot"))
    {
        Some(native_process::CancellationEvent::new()?)
    } else {
        None
    };
    if let Some(event) = &cancellation {
        command.args(["-NativeCancellationEvent", event.name()]);
    }
    let mut capture_session = if capture && mode != "capture-selected-region" {
        Some(crate::windows_capture_input::Session::begin()?)
    } else {
        None
    };
    stage(4);
    if let Some(session) = &capture_session {
        command.args([
            "-CaptureHostThreadId",
            &session.thread().to_string(),
            "-CaptureHostToken",
            &session.token().to_string(),
        ]);
    }
    command
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if cancelled(cancel.as_ref()) {
        return Err(NATIVE_CANCELLED.into());
    }
    if source.is_some_and(|expected| !expected.is_current()) {
        return Err(
            "CANCELLED: The source application changed while the previous native task was ending."
                .into(),
        );
    }
    stage(5);
    let helper_started = Instant::now();
    let helper_launch_ms = started.elapsed().as_millis() as u64;
    if capture {
        if let Ok(mut health) = windows_capture_health().lock() {
            health["helperLaunchMilliseconds"] = json!(helper_launch_ms);
            health["attemptStage"] = json!(3);
        }
    }
    if let Some(attempt) = attempt {
        update_selection_health(attempt, json!({"attemptPhase": 2}));
    }
    let mut child = command
        .spawn()
        .map_err(|error| format!("NATIVE_START: Could not start the system helper: {error}"))?;
    stage(6);
    if let Some(session) = &capture_session {
        session.bind_child(child.id());
    }
    // Drain both pipes concurrently so a long OCR result cannot deadlock wait().
    let stdout = child.stdout.take().ok_or("NATIVE: Missing output pipe.")?;
    let stderr = child.stderr.take().ok_or("NATIVE: Missing error pipe.")?;
    let read_pipe = |pipe: Box<dyn Read + Send>, limit: u64| {
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            pipe.take(limit).read_to_end(&mut bytes).map(|_| bytes)
        })
    };
    // An 8 MiB PNG expands to about 10.7 MiB of base64 plus the JSON envelope.
    let output_limit = if matches!(
        mode,
        "capture-image" | "capture-screenshot" | "capture-selected-region"
    ) {
        12
    } else {
        4
    } * 1024
        * 1024;
    let output_thread = read_pipe(Box::new(stdout), output_limit);
    let error_thread = read_pipe(Box::new(stderr), 4 * 1024 * 1024);
    let input_thread = if let Some(text) = input {
        let mut stdin = child.stdin.take().ok_or("NATIVE: Missing input pipe.")?;
        let bytes = text.as_bytes().to_vec();
        Some(std::thread::spawn(move || stdin.write_all(&bytes)))
    } else {
        None
    };
    // Helpers cancel their own picker after 120 seconds and OCR after 30 seconds.
    // The longer outer limit gives them time to dispose images and temporary files.
    let limit = if matches!(
        mode,
        "capture-ocr"
            | "capture-image"
            | "capture-screenshot"
            | "select-screenshot"
            | "capture-selected-region"
    ) {
        180
    } else {
        60
    };
    let deadline = Instant::now() + Duration::from_secs(limit);
    let mut cancellation_requested = false;
    let mut cancellation_signalled = false;
    let mut cancellation_signal_failed = false;
    let status = loop {
        if !cancellation_requested && cancelled(cancel.as_ref()) {
            cancellation_requested = true;
            if let Some(event) = &mut cancellation {
                cancellation_signalled = event.signal();
                cancellation_signal_failed = !cancellation_signalled;
            }
            if cancellation_signal_failed && capture {
                if let Ok(mut health) = windows_capture_health().lock() {
                    health["cancellationSignalFailed"] = json!(1);
                }
            }
        }
        let wait_result = native_process::wait_child(&child, 30);
        match wait_result.and_then(|_| child.try_wait()) {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => {}
            Ok(None) => {
                if let Some(session) = &mut capture_session {
                    session.close();
                }
                let _ = child.kill();
                let _ = child.wait();
                return Err(native_forced_stop_error(
                    mode,
                    "NATIVE_TIMEOUT: The system helper stopped responding.",
                ));
            }
            Err(error) => {
                if let Some(session) = &mut capture_session {
                    session.close();
                }
                let _ = child.kill();
                let _ = child.wait();
                return Err(native_forced_stop_error(
                    mode,
                    &format!("NATIVE_WAIT: Could not wait for the system helper: {error}"),
                ));
            }
        }
    };
    stage(7);
    if let Some(session) = &mut capture_session {
        session.close();
    }
    let output = output_thread
        .join()
        .map_err(|_| "NATIVE: Output reader failed.".to_string())?
        .map_err(|error| format!("NATIVE: Could not read helper output: {error}"))?;
    let errors = error_thread
        .join()
        .map_err(|_| "NATIVE: Error reader failed.".to_string())?
        .map_err(|error| format!("NATIVE: Could not read helper errors: {error}"))?;
    if let Some(thread) = input_thread {
        let written = thread
            .join()
            .map_err(|_| "NATIVE_INPUT: Input writer failed.".to_string())?;
        if status.success() {
            written
                .map_err(|error| format!("NATIVE_INPUT: Could not send clipboard text: {error}"))?;
        }
    }
    if output.is_empty() && !status.success() {
        // PowerShell startup errors can precede our JSON protocol. Do not include
        // script contents or source text in application logs.
        let detail = String::from_utf8_lossy(&errors);
        let detail: String = detail.chars().take(600).collect();
        return Err(format!(
            "NATIVE_START: System helper exited with {status}. {detail}"
        ));
    }
    if capture {
        if let Ok(reply) = serde_json::from_slice::<Value>(&output) {
            let mut safe = bounded_capture_health(&reply["captureHealth"]);
            safe["helperResponseReceived"] = json!(1);
            safe["attemptId"] = json!(capture_attempt);
            safe["attemptStage"] = json!(4);
            safe["resultOk"] = json!(u64::from(reply["ok"].as_bool().unwrap_or(false)));
            safe["displayChangedError"] =
                json!(u64::from(reply["error"].as_str().is_some_and(|error| {
                    error.starts_with("CAPTURE_DISPLAY_CHANGED:")
                })));
            safe["inputAvailableMilliseconds"] = json!(input_available_ms);
            safe["helperLaunchMilliseconds"] = json!(helper_launch_ms);
            safe["helperElapsedMilliseconds"] = json!(helper_started
                .elapsed()
                .as_millis()
                .min(u128::from(u64::MAX))
                as u64);
            safe["cancellationRequested"] = json!(u64::from(cancellation_requested));
            safe["cancellationSignalled"] = json!(u64::from(cancellation_signalled));
            safe["cancellationSignalFailed"] = json!(u64::from(cancellation_signal_failed));
            record_capture_host_state(&mut safe);
            if let Ok(mut health) = windows_capture_health().lock() {
                *health = safe;
            }
        }
    }
    if selection {
        let reply = serde_json::from_slice::<Value>(&output).unwrap_or(Value::Null);
        let mut safe = selection_health_from_reply(
            &reply,
            helper_started
                .elapsed()
                .as_millis()
                .min(u128::from(SELECTION_HEALTH_MAX)) as u64,
            cancellation_requested,
            cancellation_signalled,
            cancellation_signal_failed,
        );
        safe["attemptPhase"] = json!(3);
        safe["helperResultNonempty"] = json!(u64::from(
            reply
                .get("text")
                .and_then(Value::as_str)
                .is_some_and(|text| !text.trim().is_empty())
        ));
        if let Some(attempt) = attempt {
            update_selection_health(attempt, safe);
        }
    }
    let result = parse_response(&output, status.success());
    stage(8);
    // Clipboard restoration errors remain visible even when a task was replaced.
    if cancellation_signal_failed
        && result
            .as_ref()
            .err()
            .is_none_or(|error| !error.starts_with("CLIPBOARD_"))
    {
        return Err("NATIVE_CANCEL_SIGNAL: Windows could not signal task cancellation; the previous helper was allowed to clean up safely.".into());
    }
    if cancelled(cancel.as_ref())
        && result
            .as_ref()
            .err()
            .is_none_or(|error| !error.starts_with("CLIPBOARD_"))
    {
        return Err(NATIVE_CANCELLED.into());
    }
    if source.is_some_and(|expected| !expected.is_current())
        && result
            .as_ref()
            .err()
            .is_none_or(|error| !error.starts_with("CLIPBOARD_"))
    {
        return Err("CANCELLED: The source focus changed during selection capture.".into());
    }
    result
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn run(_mode: &str, _input: Option<&str>) -> Result<Value, String> {
    Err(
        "UNSUPPORTED_PLATFORM: Native selection and OCR currently support Windows and macOS."
            .into(),
    )
}

#[cfg(target_os = "macos")]
fn run(mode: &str, input: Option<&str>) -> Result<Value, String> {
    use std::ffi::{c_char, CString};
    use std::sync::Mutex;
    // Serialize operations that can touch the clipboard. Permission preflight
    // remains independent so Settings can inspect state during a region picker.
    static CAPTURE: Mutex<()> = Mutex::new(());
    let _capture = if matches!(
        mode,
        "selected-text"
            | "clipboard"
            | "copy"
            | "capture-ocr"
            | "capture-image"
            | "capture-screenshot"
            | "select-screenshot"
            | "capture-selected-region"
    ) {
        Some(
            CAPTURE
                .lock()
                .map_err(|_| "NATIVE: 原生操作状态不可用。".to_string())?,
        )
    } else {
        None
    };
    unsafe extern "C" {
        fn echolingo_native_run(
            mode: *const c_char,
            input: *const u8,
            input_len: usize,
            output_len: *mut usize,
        ) -> *mut u8;
        fn echolingo_native_free(output: *mut u8);
    }
    let mode = CString::new(format!("--{mode}"))
        .map_err(|_| "NATIVE_MODE: Invalid native operation.".to_string())?;
    let input = input.unwrap_or("").as_bytes();
    if input.len() > 2 * 1024 * 1024 {
        return Err("NATIVE_INPUT: 原生输入超过 2 MiB。".into());
    }
    let mut output_len = 0usize;
    // SAFETY: Swift is statically linked into the same executable. The mode is
    // NUL-terminated and the input slice remains alive for the synchronous call.
    // Its output is a byte buffer with an explicit length, released exactly once
    // using the matching Swift allocator after parsing. No Swift object or Rust
    // ownership crosses this C ABI, and this entry never calls exit().
    let output = unsafe {
        echolingo_native_run(mode.as_ptr(), input.as_ptr(), input.len(), &mut output_len)
    };
    if output.is_null() {
        return Err("NATIVE_PROTOCOL: 原生模块未返回结果。".into());
    }
    let result = if output_len == 0 || output_len > 12 * 1024 * 1024 {
        Err("NATIVE_PROTOCOL: 原生返回结果为空或超限。".into())
    } else {
        // SAFETY: The native ABI guarantees an allocated buffer of output_len
        // bytes, and it stays allocated through parse_response.
        parse_response(
            unsafe { std::slice::from_raw_parts(output, output_len) },
            true,
        )
    };
    // SAFETY: This buffer was returned by echolingo_native_run and is freed once.
    unsafe { echolingo_native_free(output) };
    result
}

// Cached paths are an optimization, not proof of the file's current contents.
// Bound every read to the embedded DLL's exact size and never load a changed
// (even otherwise valid) assembly or silently repair it during a shortcut.
#[cfg(any(target_os = "windows", test))]
fn verify_native_assembly(path: &std::path::Path, expected: &[u8]) -> Result<(), String> {
    use std::io::Read;
    let check = (|| -> std::io::Result<bool> {
        let metadata = std::fs::symlink_metadata(path)?;
        if !metadata.is_file()
            || metadata.file_type().is_symlink()
            || metadata.len() != expected.len() as u64
        {
            return Ok(false);
        }
        let file = std::fs::File::open(path)?;
        if file.metadata()?.len() != expected.len() as u64 {
            return Ok(false);
        }
        let mut actual = Vec::with_capacity(expected.len());
        file.take(expected.len() as u64 + 1)
            .read_to_end(&mut actual)?;
        Ok(actual == expected)
    })();
    if check.unwrap_or(false) {
        Ok(())
    } else {
        Err("NATIVE_ASSEMBLY: The packaged Windows native DLL changed or is unavailable. Restart or reinstall EchoLingo.".into())
    }
}

#[cfg(target_os = "windows")]
fn rust_capture_enabled() -> bool {
    // Only an explicit diagnostic opt-out selects the legacy backend.
    // Native failures are returned unchanged; never retry capture via PowerShell.
    std::env::var_os("ECHOLINGO_RUST_CAPTURE").is_none_or(|value| value != "0")
}

#[cfg(target_os = "windows")]
fn rust_capture_command(mode: &str) -> Result<std::process::Command, String> {
    use sha2::{Digest, Sha256};
    use std::os::windows::process::CommandExt;
    static HELPER: std::sync::OnceLock<Result<std::path::PathBuf, String>> =
        std::sync::OnceLock::new();
    const BYTES: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/echolingo-native-capture.exe"));
    let path = HELPER
        .get_or_init(|| {
            let local =
                std::env::var_os("LOCALAPPDATA").ok_or("NATIVE: LOCALAPPDATA is unavailable.")?;
            let folder = std::path::PathBuf::from(local).join("EchoLingo/native");
            ensure_private_directory(&folder)?;
            materialize(
                &folder,
                &format!("echolingo-capture-{:x}.exe", Sha256::digest(BYTES)),
                BYTES,
            )
        })
        .as_ref()
        .map_err(Clone::clone)?;
    verify_native_assembly(path,BYTES).map_err(|_|"NATIVE_BINARY: The packaged native capture executable changed or is unavailable. Restart or reinstall EchoLingo.".to_owned())?;
    let mut command = std::process::Command::new(path);
    command
        .args([
            "-Mode",
            mode,
            "-CaptureOwnerProcessId",
            &std::process::id().to_string(),
        ])
        .creation_flags(0x08000000);
    Ok(command)
}

#[cfg(target_os = "windows")]
fn native_command(mode: &str) -> Result<std::process::Command, String> {
    if matches!(
        mode,
        "capture-screenshot" | "select-screenshot" | "capture-selected-region"
    ) || (mode == "capture-image" && rust_capture_enabled())
    {
        // Screenshot mode has no legacy fallback: a failed native/security
        // check must never retry through a less restrictive capture backend.
        return rust_capture_command(mode);
    }
    use sha2::{Digest, Sha256};
    use std::os::windows::process::CommandExt;
    use std::sync::OnceLock;
    static HELPER: OnceLock<Result<(std::path::PathBuf, std::path::PathBuf), String>> =
        OnceLock::new();
    let (path, assembly) = HELPER
        .get_or_init(|| {
            let local =
                std::env::var_os("LOCALAPPDATA").ok_or("NATIVE: LOCALAPPDATA is unavailable.")?;
            let folder = std::path::PathBuf::from(local).join("EchoLingo/native");
            ensure_private_directory(&folder)?;
            // Windows PowerShell 5.1 needs a BOM to decode non-ASCII source reliably.
            let mut bytes = vec![0xef, 0xbb, 0xbf];
            bytes.extend_from_slice(include_bytes!(concat!(
                env!("OUT_DIR"),
                "/echolingo-windows-launcher.ps1"
            )));
            let script = materialize(&folder, "echolingo-native-helper.ps1", &bytes)?;
            let dll = include_bytes!(concat!(env!("OUT_DIR"), "/echolingo-windows-native.dll"));
            let digest = format!("{:x}", Sha256::digest(dll));
            let assembly = materialize(&folder, &format!("echolingo-native-{digest}.dll"), dll)?;
            Ok((script, assembly))
        })
        .as_ref()
        .map_err(Clone::clone)?;
    verify_native_assembly(
        assembly,
        include_bytes!(concat!(env!("OUT_DIR"), "/echolingo-windows-native.dll")),
    )?;
    let system_root = std::env::var_os("SystemRoot").ok_or("NATIVE: SystemRoot is unavailable.")?;
    let powershell = std::path::PathBuf::from(system_root)
        .join("System32/WindowsPowerShell/v1.0/powershell.exe");
    let mut command = std::process::Command::new(powershell);
    command
        .args([
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-STA",
            "-ExecutionPolicy",
            "Bypass",
            "-File",
        ])
        .arg(path)
        .args(["-Mode", mode, "-NativeAssemblyPath"])
        .arg(assembly);
    // No command shell, interpolation, user-supplied code, execution-policy change
    // to the machine, or visible console window. Copy text travels through stdin.
    if mode == "selected-text" {
        command.args(["-ExcludedSourceProcessId", &std::process::id().to_string()]);
    }
    command.creation_flags(0x08000000); // CREATE_NO_WINDOW
    Ok(command)
}

#[cfg(target_os = "windows")]
mod native_process {
    use super::NativeSourceSnapshot;
    use std::ffi::c_void;
    use std::os::windows::io::AsRawHandle;
    #[repr(C)]
    struct GuiThreadInfo {
        size: u32,
        flags: u32,
        active: *mut c_void,
        focus: *mut c_void,
        capture: *mut c_void,
        menu_owner: *mut c_void,
        move_size: *mut c_void,
        caret: *mut c_void,
        caret_rect: [i32; 4],
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateEventW(
            attributes: *const c_void,
            manual: i32,
            initial: i32,
            name: *const u16,
        ) -> *mut c_void;
        fn SetEvent(event: *mut c_void) -> i32;
        fn CloseHandle(handle: *mut c_void) -> i32;
        fn WaitForSingleObject(handle: *mut c_void, milliseconds: u32) -> u32;
        fn GetLastError() -> u32;
    }
    #[link(name = "user32")]
    unsafe extern "system" {
        fn GetForegroundWindow() -> *mut c_void;
        fn GetWindowThreadProcessId(window: *mut c_void, pid: *mut u32) -> u32;
        fn GetGUIThreadInfo(thread: u32, info: *mut GuiThreadInfo) -> i32;
        fn GetAncestor(window: *mut c_void, flags: u32) -> *mut c_void;
    }
    #[link(name = "bcrypt")]
    unsafe extern "system" {
        fn BCryptGenRandom(algorithm: *mut c_void, buffer: *mut u8, length: u32, flags: u32)
            -> i32;
    }
    pub fn source_snapshot() -> Result<NativeSourceSnapshot, String> {
        let window = unsafe { GetForegroundWindow() };
        let mut process = 0;
        let thread = unsafe { GetWindowThreadProcessId(window, &mut process) };
        if window.is_null() || thread == 0 || process == 0 {
            return Err("SELECTION_SOURCE_CHANGED: The source application is unavailable.".into());
        }
        // Record native focus at the shortcut, before helper startup. Root
        // HWND/PID alone cannot distinguish two editors in the same window.
        // This is bounded Win32 metadata, never a UIA query on the UI thread.
        let mut info: GuiThreadInfo = unsafe { std::mem::zeroed() };
        info.size = std::mem::size_of::<GuiThreadInfo>() as u32;
        if unsafe { GetGUIThreadInfo(thread, &mut info) } == 0
            || unsafe { GetForegroundWindow() } != window
            || (!info.focus.is_null()
                && unsafe { GetAncestor(info.focus, 2) } != unsafe { GetAncestor(window, 2) })
        {
            return Err("SELECTION_SOURCE_CHANGED: The source focus is unavailable.".into());
        }
        Ok(NativeSourceSnapshot {
            window: window as isize,
            process,
            thread,
            focus: info.focus as isize,
        })
    }
    pub struct CancellationEvent {
        handle: *mut c_void,
        name: String,
        signalled: bool,
    }
    impl CancellationEvent {
        pub fn new() -> Result<Self, String> {
            let mut bytes = [0u8; 16];
            if unsafe { BCryptGenRandom(std::ptr::null_mut(), bytes.as_mut_ptr(), 16, 2) } < 0 {
                return Err("NATIVE_CANCEL: Windows could not prepare task cancellation.".into());
            }
            let suffix: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
            let name = format!("Local\\EchoLingo-cancel-{}-{suffix}", std::process::id());
            let wide: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
            let handle = unsafe { CreateEventW(std::ptr::null(), 1, 0, wide.as_ptr()) };
            let error = unsafe { GetLastError() };
            if handle.is_null() {
                return Err("NATIVE_CANCEL: Windows could not create task cancellation.".into());
            }
            if error == 183 {
                unsafe {
                    CloseHandle(handle);
                };
                return Err(
                    "NATIVE_CANCEL: Windows returned an existing cancellation session.".into(),
                );
            }
            Ok(Self {
                handle,
                name,
                signalled: false,
            })
        }
        pub fn name(&self) -> &str {
            &self.name
        }
        pub fn signal(&mut self) -> bool {
            if !self.signalled {
                self.signalled = unsafe { SetEvent(self.handle) } != 0;
            }
            self.signalled
        }
    }
    impl Drop for CancellationEvent {
        fn drop(&mut self) {
            unsafe {
                CloseHandle(self.handle);
            }
        }
    }
    pub fn wait_child(child: &std::process::Child, milliseconds: u32) -> std::io::Result<()> {
        // This worker owns no HWND and waits on actual process completion;
        // completion wakes immediately, with only cancellation polling bounded.
        match unsafe { WaitForSingleObject(child.as_raw_handle(), milliseconds) } {
            0 | 258 => Ok(()),
            _ => Err(std::io::Error::last_os_error()),
        }
    }
}

#[cfg(target_os = "windows")]
fn ensure_private_directory(path: &std::path::Path) -> Result<(), String> {
    std::fs::create_dir_all(path)
        .map_err(|error| format!("NATIVE_CACHE: Cannot create helper directory: {error}"))?;
    let metadata =
        std::fs::symlink_metadata(path).map_err(|error| format!("NATIVE_CACHE: {error}"))?;
    if !metadata.is_dir() || metadata.file_type().is_symlink() {
        return Err(
            "NATIVE_CACHE: The helper cache must be a real directory, not a symlink.".into(),
        );
    }
    Ok(())
}

#[cfg(target_os = "windows")]
fn materialize(
    folder: &std::path::Path,
    name: &str,
    bytes: &[u8],
) -> Result<std::path::PathBuf, String> {
    use std::io::Write;
    let destination = folder.join(name);
    if let Ok(metadata) = std::fs::symlink_metadata(&destination) {
        if metadata.file_type().is_symlink() || !metadata.is_file() {
            return Err("NATIVE_CACHE: The helper path is not a regular file.".into());
        }
        if std::fs::read(&destination).ok().as_deref() == Some(bytes) {
            return Ok(destination);
        }
    }
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|_| "NATIVE_CACHE: System clock is unavailable.".to_string())?
        .as_nanos();
    let temporary = folder.join(format!(".{name}-{}-{nonce}", std::process::id()));
    let result = (|| -> std::io::Result<()> {
        let mut options = std::fs::OpenOptions::new();
        options.create_new(true).write(true);
        let mut file = options.open(&temporary)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        #[cfg(target_os = "windows")]
        if destination.exists() {
            // Windows rename does not replace an existing destination. This
            // directory inherits the current user's LocalAppData ACL.
            std::fs::remove_file(&destination)?;
        }
        std::fs::rename(&temporary, &destination)?;
        Ok(())
    })();
    if let Err(error) = result {
        let _ = std::fs::remove_file(&temporary);
        return Err(format!("NATIVE_CACHE: Cannot extract helper: {error}"));
    }
    Ok(destination)
}

#[cfg(test)]
mod tests {
    use serde_json::{json, Value};

    #[test]
    fn clipboard_probe_diagnostics_are_numeric_only() {
        let safe = super::bounded_selection_health(&json!({
            "copyHtmlProbeEnabled": 1, "copyHtmlSnapshotPayloadBytes": 45,
            "copyHtmlSnapshotOleChars": 0, "copyHtmlRestoreEqual": 0,
            "copyHtmlSnapshot": "private", "copyHtmlNonce": "private",
            "copyHtmlRestorePayloadBytes": -1, "copyHtmlSnapshotEqual": "private",
            "copyUnicodeSnapshotOleChars": 42, "copyUnicodeRestoreEqual": 0,
            "copyRtfRestorePayloadBytes": 46, "copyUnicodeNonce": "private",
            "copyRtfPayload": "private", "copyUnicodeRestoreError": -1
        }));
        assert_eq!(
            safe,
            json!({"copyHtmlProbeEnabled":1,"copyHtmlSnapshotPayloadBytes":45,"copyHtmlSnapshotOleChars":0,"copyHtmlRestoreEqual":0,"copyUnicodeSnapshotOleChars":42,"copyUnicodeRestoreEqual":0,"copyRtfRestorePayloadBytes":46})
        );
    }

    #[test]
    fn keyboard_focus_follows_the_first_child_chain_and_stops_on_a_cycle() {
        assert_eq!(
            super::keyboard_focus_target("top", |value| (value == "top").then_some("webview")),
            "webview"
        );
        assert_eq!(
            super::keyboard_focus_target("top", |value| match value {
                "top" => Some("host"),
                "host" => Some("render"),
                _ => None,
            }),
            "render"
        );
        assert_eq!(
            super::keyboard_focus_target("a", |value| match value {
                "a" => Some("b"),
                "b" => Some("a"),
                _ => None,
            }),
            "b"
        );
        assert_eq!(
            super::keyboard_focus_target("only", |_| None::<&str>),
            "only"
        );
    }
    #[test]
    fn forced_selection_stop_never_claims_clipboard_cleanup_or_hides_its_warning() {
        assert!(
            super::native_forced_stop_error("selected-text", "NATIVE_WAIT")
                .starts_with("CLIPBOARD_RESTORE_SKIPPED:")
        );
        assert_eq!(
            super::native_forced_stop_error("capture-ocr", "NATIVE_WAIT"),
            "NATIVE_WAIT"
        );
    }
    #[test]
    fn superseded_requests_return_before_any_native_helper_or_image_is_started() {
        use std::sync::{atomic::AtomicBool, Arc};
        for result in [
            super::selected_text_cancelable(Arc::new(AtomicBool::new(true))),
            super::capture_ocr_cancelable(Arc::new(AtomicBool::new(true))),
            super::capture_image_cancelable(Arc::new(AtomicBool::new(true))),
            super::capture_screenshot_cancelable(Arc::new(AtomicBool::new(true))),
        ] {
            assert_eq!(result.unwrap_err(), super::NATIVE_CANCELLED);
        }
    }
    #[test]
    fn capture_image_validation_is_shared_by_ordinary_and_cancelable_paths() {
        let image = String::from("fixture-only");
        let allocation = image.as_ptr();
        let mut response = serde_json::json!({"ok":true});
        response["imageBase64"] = serde_json::Value::String(image);
        let extracted = super::image_response(response).unwrap();
        assert_eq!(extracted, "fixture-only");
        assert_eq!(extracted.as_ptr(), allocation);
        assert!(super::image_response(serde_json::json!({"imageBase64":""})).is_err());
        assert!(super::image_response(serde_json::json!({"imageBase64":123})).is_err());
        assert!(super::image_response(serde_json::json!({"text":"not-an-image"})).is_err());
    }
    #[test]
    fn native_assembly_cache_rechecks_mutation_after_initial_success_without_repair() {
        let directory = std::env::temp_dir().join(format!(
            "echolingo-assembly-integrity-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir(&directory).unwrap();
        let path = directory.join("generated.dll");
        let expected = b"MZ-generated-assembly-identity-A";
        std::fs::write(&path, expected).unwrap();
        assert!(super::verify_native_assembly(&path, expected).is_ok());
        // A same-length replacement, not only corrupt/missing DLL loading,
        // must be rejected after the path has already passed its first check.
        let changed = b"MZ-generated-assembly-identity-B";
        std::fs::write(&path, changed).unwrap();
        let error = super::verify_native_assembly(&path, expected).unwrap_err();
        assert!(error.starts_with("NATIVE_ASSEMBLY:"));
        assert_eq!(std::fs::read(&path).unwrap(), changed);
        std::fs::write(&path, b"MZ-oversized-generated-assembly-identity-B-extra").unwrap();
        assert!(super::verify_native_assembly(&path, expected).is_err());
        std::fs::remove_file(&path).unwrap();
        assert!(super::verify_native_assembly(&path, expected).is_err());
        std::fs::remove_dir(directory).unwrap();
    }

    #[test]
    fn capture_health_keeps_only_bounded_unsigned_metadata_even_on_failure() {
        let safe = super::bounded_capture_health(&serde_json::json!({
            "hookMouseDowns": 0, "hookMouseUps": 7, "hookMouseMoves": 42,
            "knownPointer": 1, "desktopMatched": 1, "mismatchKind": 1,
            "inputBackend": 2, "mouseHookInstalled": 0,
            "inputPlaneDowns": 1, "inputPlaneUps": 1, "inputPlaneMoves": 18,
            "inputPlaneCount": 2, "inputPlaneVisibleCount": 0,
            "inputPlaneRemainingAfterCleanup": 0, "inputPlaneFallbackUsed": 1,
            "uiPhase": "original text", "dragging": -1,
            "source": "never retain", "title": "never retain", "imageBase64": "never retain",
            "trajectory": [1, 2, 3], "credentials": {"value": "never retain"}
        }));
        assert_eq!(
            safe,
            serde_json::json!({"hookMouseDowns":0,"hookMouseUps":7,"hookMouseMoves":42,"knownPointer":1,"desktopMatched":1,"mismatchKind":1,
                "inputBackend":2,"mouseHookInstalled":0,"inputPlaneDowns":1,"inputPlaneUps":1,"inputPlaneMoves":18,
                "inputPlaneCount":2,"inputPlaneVisibleCount":0,"inputPlaneRemainingAfterCleanup":0,"inputPlaneFallbackUsed":1})
        );
        assert_eq!(
            super::bounded_capture_health(&serde_json::json!(null)),
            serde_json::json!({})
        );
    }

    #[test]
    fn capture_frame_timings_are_bounded_numeric_metadata_only() {
        let safe = super::bounded_capture_health(&json!({
            "captureFrameCount": 63, "captureDraggingFrameCount": 24,
            "captureFrameStartGapMillisecondsMax": 46,
            "captureFrameRenderMillisecondsTotal": 980,
            "captureFrameRenderMillisecondsMax": 46,
            "magnifierRenderMillisecondsTotal": 870,
            "magnifierRenderMillisecondsMax": 38,
            "magnifierSampleMillisecondsTotal": 600,
            "magnifierSampleMillisecondsMax": 30,
            "magnifierComposeMillisecondsTotal": 70,
            "magnifierComposeMillisecondsMax": 4,
            "magnifierPresentMillisecondsTotal": 200,
            "magnifierPresentMillisecondsMax": 12,
            "magnifierClearMillisecondsTotal": 30,
            "magnifierClearMillisecondsMax": 3,
            "magnifierGetDcMillisecondsTotal": 50,
            "magnifierGetDcMillisecondsMax": 4,
            "magnifierBitBltMillisecondsTotal": 490,
            "magnifierBitBltMillisecondsMax": 30,
            "magnifierReleaseDcMillisecondsTotal": 30,
            "magnifierReleaseDcMillisecondsMax": 3,
            "magnifierSampleFlushMillisecondsTotal": 4,
            "magnifierSampleFlushMillisecondsMax": 2,
            "magnifierSampleCompleted": 30,
            "magnifierStaleFrames": 2,
            "magnifierFrameAgeMillisecondsMax": 80,
            "magnifierSampleThreadStopped": 1,
            "captureFramePixels": "private", "captureFramePointer": [100, 200]
        }));
        assert_eq!(safe.as_object().unwrap().len(), 27);
        assert_eq!(safe["captureFrameCount"], 63);
        for boundary in [0, 10_000_000] {
            let input: serde_json::Map<String, Value> = safe
                .as_object()
                .unwrap()
                .keys()
                .map(|field| (field.clone(), json!(boundary)))
                .collect();
            let input = Value::Object(input);
            assert_eq!(super::bounded_capture_health(&input), input);
        }
        for invalid in [
            json!(-1),
            json!(10_000_001),
            json!(true),
            json!("private"),
            json!([1]),
        ] {
            assert_eq!(
                super::bounded_capture_health(&json!({
                    "captureFrameCount": invalid, "captureDraggingFrameCount": invalid,
                    "captureFrameStartGapMillisecondsMax": invalid,
                    "captureFrameRenderMillisecondsTotal": invalid,
                    "captureFrameRenderMillisecondsMax": invalid,
                    "magnifierRenderMillisecondsTotal": invalid,
                    "magnifierRenderMillisecondsMax": invalid,
                    "magnifierSampleMillisecondsTotal": invalid,
                    "magnifierSampleMillisecondsMax": invalid,
                    "magnifierComposeMillisecondsTotal": invalid,
                    "magnifierComposeMillisecondsMax": invalid,
                    "magnifierPresentMillisecondsTotal": invalid,
                    "magnifierPresentMillisecondsMax": invalid,
                    "magnifierClearMillisecondsTotal": invalid,
                    "magnifierClearMillisecondsMax": invalid,
                    "magnifierGetDcMillisecondsTotal": invalid,
                    "magnifierGetDcMillisecondsMax": invalid,
                    "magnifierBitBltMillisecondsTotal": invalid,
                    "magnifierBitBltMillisecondsMax": invalid,
                    "magnifierReleaseDcMillisecondsTotal": invalid,
                    "magnifierReleaseDcMillisecondsMax": invalid,
                    "magnifierSampleFlushMillisecondsTotal": invalid,
                    "magnifierSampleFlushMillisecondsMax": invalid,
                    "magnifierSampleCompleted": invalid,
                    "magnifierStaleFrames": invalid,
                    "magnifierFrameAgeMillisecondsMax": invalid,
                    "magnifierSampleThreadStopped": invalid
                })),
                json!({})
            );
        }
    }
    #[test]
    fn capture_topology_health_accepts_signed_coordinates_but_never_content() {
        assert_eq!(
            super::bounded_capture_health(&json!({
                "displayInvalidationReason": 4, "displayInvalidationPhase": 2,
                "displayBeforeX": -1920, "displayAfterY": -300,
                "displayBeforeY": 2147483648i64, "displayAfterX": "secret",
                "displayExpectedDpi": 144, "displayObservedDpi": 192,
                "monitorName": "private", "nativeTypesReadyMilliseconds": 180
            })),
            json!({"displayInvalidationReason":4,"displayInvalidationPhase":2,
            "displayBeforeX":-1920,"displayAfterY":-300,"displayExpectedDpi":144,
            "displayObservedDpi":192,"nativeTypesReadyMilliseconds":180})
        );
    }

    #[test]
    fn selection_health_rejects_content_unknown_fields_and_invalid_numeric_types() {
        let safe = super::bounded_selection_health(&json!({
            "selectionQueryCount": 7,
            "selectionQuery1Stage": 11,
            "selectionQuery1IdentityCompared": 1,
            "selectionQuery1IdentityEqual": 0,
            "selectionQuery1Depth": -1,
            "selectionQuery2Stage": "selected source text",
            "selectionQuery2Depth": [4],
            "selectionQuery2IdentityEqual": true,
            "selectionQuery2RootWalkReason": {"text":"private"},
            "selectionQuery2ExceptionKind": 1.0,
            "selectionQuery3Milliseconds": 10_000_001_u64,
            "selectionQuery16Milliseconds": 10_000_000,
            "selectionQuery0Stage": 1,
            "selectionQuery01Stage": 1,
            "selectionQuery17Stage": 1,
            "selectionQuery1InitialRoleId": 50033,
            "selectionQuery1SelectionLength": 20,
            "helperElapsedMilliseconds": 9,
            "source": "private", "title":"private", "clipboard":"private",
            "pid": 234, "hwnd": 567, "credentials":{"key":"dummy"}
        }));
        assert_eq!(
            safe,
            json!({
                "selectionQueryCount":7,"selectionQuery1Stage":11,
                "selectionQuery1IdentityCompared":1,"selectionQuery1IdentityEqual":0,
                "selectionQuery16Milliseconds":10_000_000
            })
        );
    }

    #[test]
    fn copy_diagnostics_allow_only_bounded_scalar_metadata() {
        // Keep each json! expansion small without dropping any privacy cases
        // or raising the crate-wide macro recursion limit for a test fixture.
        let mut diagnostics = serde_json::Map::new();
        for fields in [
            json!({
                "copyStrategy": 1, "copyPhase": 4, "copyNativeContextValid": 1,
                "copyNativeContextChecks": 6, "copyNativeGuardReason": 0,
                "copyNativeInvalidReason": 10, "copyNativeGtiSucceeded": 1,
                "copyNativeGtiFlags": 0, "copyNativeFocusPresent": 1,
                "copyNativeFocusProcessMatchesForeground": 0, "copyNativeFocusRootMatchesForeground": 1,
                "copyNativeActivePresent": 1, "copyNativeActiveRootMatchesForeground": 1
            }),
            json!({
                "copyNativeEditable": 2, "copyNativeProtection": 0,
                "copyNativeSelectionKnown": 1, "copyNativeSelectionNonempty": 1,
                "copyProtectionProbe": 2, "copyProtectionProbeMilliseconds": 250,
                "copyProtectionUnknown": 1, "copySnapshotOutcome": 1,
                "copyDispatchInserted": 4, "copyOwnInputObserved": 1,
                "copyOwnerOutcome": 1, "copyClipboardRestored": 1, "copyTerminalReason": 0,
                "copyClipboardOutcome": 3, "copyWaitElapsedMilliseconds": 1200
            }),
            json!({
                "copySnapshotStage": 4, "copySnapshotFailureKind": 4,
                "copySnapshotFormatKind": 7, "copySnapshotFormatCount": 4,
                "copySnapshotFormatsSaved": 2, "copySnapshotEmptyMarkers": 1,
                "copySnapshotFormatName": "private", "copySnapshotExceptionMessage": "private",
                "copyText": "private", "copyTitle": "private", "attemptId": 1,
                "copyNativeFocusProcess": 2468, "copyNativeForeground": 1234,
                "actionResultNonempty": 1
            }),
        ] {
            diagnostics.extend(fields.as_object().unwrap().clone());
        }
        let safe = super::bounded_selection_health(&Value::Object(diagnostics));
        assert_eq!(safe.as_object().unwrap().len(), 34);
        assert_eq!(safe["copyDispatchInserted"], 4);
        assert_eq!(safe["copySnapshotFailureKind"], 4);
        assert_eq!(safe["copySnapshotEmptyMarkers"], 1);
        assert_eq!(safe["copyClipboardOutcome"], 3);
        assert_eq!(safe["copyWaitElapsedMilliseconds"], 1200);
        for invalid in [
            json!(-1),
            json!(10_000_001),
            json!(1.5),
            json!(true),
            json!("private"),
            json!([1]),
        ] {
            assert_eq!(
                super::bounded_selection_health(
                    &json!({"copyTerminalReason": invalid, "copyClipboardOutcome": invalid, "copyWaitElapsedMilliseconds": invalid,
                        "copySnapshotStage": invalid, "copySnapshotFailureKind": invalid, "copySnapshotFormatKind": invalid,
                        "copySnapshotFormatCount": invalid, "copySnapshotFormatsSaved": invalid, "copySnapshotEmptyMarkers": invalid})
                ),
                json!({})
            );
        }
    }

    #[test]
    fn selection_attempt_reset_precedes_helper_and_rejects_late_previous_diagnostics() {
        use crate::model::WindowsSelectionStrategy;
        let mut health = super::SelectionHealth::default();
        let old = health.begin(WindowsSelectionStrategy::Auto);
        health.update(old, json!({"helperResponseReceived": 1, "copyPhase": 7}));
        let new = health.begin(WindowsSelectionStrategy::Copy);
        assert_eq!(health.value["helperResponseReceived"], 0);
        assert_eq!(health.value["configuredCopyStrategy"], 1);
        assert!(health.value.get("copyPhase").is_none());
        health.update(old, json!({"helperResponseReceived": 1, "copyPhase": 8}));
        assert_eq!(health.value["helperResponseReceived"], 0);
        health.update(new, json!({"attemptPhase": 4, "actionResultOk": 0}));
        assert_eq!(health.value["attemptPhase"], 4);
        assert_eq!(health.value["helperResponseReceived"], 0);
        assert_eq!(health.value["actionResultOk"], 0);
    }

    #[test]
    fn selection_failure_health_distinguishes_pre_helper_errors_without_error_text() {
        for (error, expected) in [
            (None, 0),
            (Some("CANCELLED: synthetic source changed"), 1),
            (Some("NO_SELECTION: synthetic empty"), 2),
            (Some("COPY_NO_UPDATE: synthetic clipboard timeout"), 9),
            (Some("SELECTION: synthetic empty"), 2),
            (Some("NATIVE_START: synthetic startup"), 3),
            (Some("NATIVE_PROTOCOL: synthetic malformed reply"), 4),
            (Some("NATIVE_WAIT: synthetic wait failure"), 5),
            (Some("NATIVE_TIMEOUT: synthetic timeout"), 6),
            (
                Some("CLIPBOARD_RESTORE_SKIPPED: synthetic cleanup failure"),
                7,
            ),
            (Some("synthetic unknown error"), 8),
        ] {
            assert_eq!(super::selection_error_kind(error), expected);
        }
        let mut health = super::SelectionHealth::default();
        let old = health.begin(crate::model::WindowsSelectionStrategy::Copy);
        let latest = health.begin(crate::model::WindowsSelectionStrategy::Copy);
        health.update(old, json!({"actionErrorKind": 1, "nativeBoundaryStage": 6}));
        assert!(health.value.get("actionErrorKind").is_none());
        assert_eq!(health.value["nativeBoundaryStage"], 0);
        health.update(latest, json!({"actionErrorKind": super::selection_error_kind(Some("NATIVE_START: synthetic"))}));
        assert_eq!(health.value["actionErrorKind"], 3);
        assert!(health.value["attemptStartedAtUnixMs"].as_u64().unwrap() > 0);
        assert!(!health.value.to_string().contains("synthetic"));
    }

    #[test]
    fn selection_health_bounds_all_query_slots_and_rejects_malformed_health() {
        let mut input = serde_json::Map::new();
        for index in 1..=17 {
            for suffix in [
                "Stage",
                "Depth",
                "IdentityCompared",
                "IdentityEqual",
                "RootWalkReason",
                "ExceptionKind",
                "Milliseconds",
            ] {
                input.insert(format!("selectionQuery{index}{suffix}"), json!(0));
            }
        }
        input.insert("selectionQueryCount".into(), json!(10_000_000));
        let safe = super::bounded_selection_health(&Value::Object(input));
        assert_eq!(safe.as_object().unwrap().len(), 16 * 7 + 1);
        assert_eq!(safe["selectionQueryCount"], 10_000_000);
        assert_eq!(safe["selectionQuery16ExceptionKind"], 0);
        assert!(safe.get("selectionQuery17Stage").is_none());
        for malformed in [
            Value::Null,
            json!([]),
            json!("private"),
            json!(42),
            json!(false),
            json!({}),
        ] {
            assert_eq!(super::bounded_selection_health(&malformed), json!({}));
        }
    }

    #[test]
    fn selection_health_process_metadata_comes_only_from_our_boundary() {
        let reply = json!({
            "ok":false, "error":"private source must not be retained",
            "text":"private", "captureHealth":{
                "selectionQueryCount":1, "selectionQuery1ExceptionKind":5,
                "helperResponseReceived":0, "helperElapsedMilliseconds":1,
                "cancellationRequested":0, "cancellationSignalled":99,
                "cancellationSignalFailed":"private"
            }
        });
        let safe = super::selection_health_from_reply(&reply, u64::MAX, true, false, true);
        assert_eq!(
            safe,
            json!({
                "selectionQueryCount":1,"selectionQuery1ExceptionKind":5,
                "helperResponseReceived":1,"helperElapsedMilliseconds":10_000_000,
                "cancellationRequested":1,"cancellationSignalled":0,"cancellationSignalFailed":1
            })
        );
        let invalid_json = serde_json::from_slice::<Value>(b"{not-json").unwrap_or(Value::Null);
        for malformed in [invalid_json, json!([]), json!("private"), json!(false)] {
            let empty = super::selection_health_from_reply(&malformed, 0, false, false, false);
            assert_eq!(
                empty,
                json!({
                    "helperResponseReceived":0,"helperElapsedMilliseconds":0,
                    "cancellationRequested":0,"cancellationSignalled":0,"cancellationSignalFailed":0
                })
            );
        }
    }

    #[test]
    fn hide_confirms_native_state_when_runtime_hide_was_a_cached_noop() {
        let visible = std::cell::Cell::new(true);
        // Runtime returns Ok with its VISIBLE flag already false, although
        // passive native presentation left the real window on screen.
        let result = super::finish_window_hide(Ok(()), || visible.set(false), || visible.get());
        assert!(result.is_ok());
        assert!(!visible.get());
    }

    #[test]
    fn hide_reports_a_still_visible_native_window_after_successful_dispatch() {
        let attempted = std::cell::Cell::new(false);
        let result = super::finish_window_hide(Ok(()), || attempted.set(true), || true);
        assert!(attempted.get());
        assert!(result.unwrap_err().starts_with("WINDOW_HIDE:"));
    }

    #[test]
    fn runtime_hide_failure_does_not_skip_native_hide_or_hide_its_error() {
        let visible = std::cell::Cell::new(true);
        let result = super::finish_window_hide(
            Err("runtime dispatch failed".into()),
            || visible.set(false),
            || visible.get(),
        );
        assert!(!visible.get());
        assert_eq!(result.unwrap_err(), "runtime dispatch failed");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn mac_popup_behavior_mask_uses_production_abi_without_window_or_permission_operations() {
        unsafe extern "C" {
            fn echolingo_popup_behavior_mask_for_version(current: u64, modern: i32) -> u64;
        }
        let join_all_spaces = 1;
        let move_to_active_space = 1 << 1;
        let primary = 1 << 7;
        let auxiliary = 1 << 8;
        let none = 1 << 9;
        let modern_roles = (1 << 16) | (1 << 17) | (1 << 18);
        let conflicting = move_to_active_space | primary | none | modern_roles;
        let unrelated = (1 << 4) | (1 << 6) | (1 << 12) | (1 << 40);
        for modern in [0, 1] {
            let required = join_all_spaces | auxiliary | if modern != 0 { 1 << 18 } else { 0 };
            for mask in [0, conflicting, required, unrelated, unrelated | conflicting] {
                // SAFETY: This ABI only transforms an integer mask. It does not
                // instantiate NSApplication, touch windows or request permissions.
                let result = unsafe { echolingo_popup_behavior_mask_for_version(mask, modern) };
                assert_eq!(result, (mask & !conflicting) | required);
                assert_eq!(
                    unsafe { echolingo_popup_behavior_mask_for_version(result, modern) },
                    result
                );
            }
        }
    }

    #[test]
    fn system_translation_input_rejects_invalid_languages_and_unbounded_text() {
        for (source, target) in [
            ("", "en"),
            ("en", "auto"),
            ("en;open", "zh-Hans"),
            ("auto", ""),
        ] {
            assert!(super::system_translation_input(source, target, Some("fixture")).is_err());
        }
        assert!(super::system_translation_input("auto", "zh-Hans", Some(" ")).is_err());
        assert!(
            super::system_translation_input("en", "zh-Hans", Some(&"a".repeat(20_001))).is_err()
        );
        let encoded =
            super::system_translation_input("auto", "zh-Hant", Some("段落一。\n\nparagraph two\0"))
                .unwrap();
        let value: serde_json::Value = serde_json::from_str(&encoded).unwrap();
        assert_eq!(value["text"], "段落一。\n\nparagraph two\0");
        assert_eq!(value["target"], "zh-Hant");
    }
    use super::parse_response;

    #[cfg(any(target_os = "macos", target_os = "windows"))]
    #[test]
    fn pointer_query_returns_finite_screen_coordinates_without_synthesizing_input() {
        let (_, x, y) = super::pointer_state().expect("Native pointer query must be available");
        assert!(x.is_finite() && y.is_finite());
    }

    #[test]
    fn native_json_preserves_unicode_and_cancellation() {
        let value = parse_response(
            "{\"ok\":true,\"text\":\"回声译\\nEchoLingo\"}".as_bytes(),
            true,
        )
        .unwrap();
        assert_eq!(value["text"], "回声译\nEchoLingo");
        assert_eq!(
            parse_response(br#"{"ok":false,"error":"CANCELLED: Escape"}"#, false).unwrap_err(),
            "CANCELLED: Escape"
        );
        assert!(parse_response(br#"{"ok":true,"text":"partial"}"#, false).is_err());
        assert!(parse_response(b"not JSON", true)
            .unwrap_err()
            .starts_with("NATIVE_PROTOCOL:"));
    }

    #[test]
    fn permission_actions_reject_arbitrary_destinations_before_native_ui() {
        for kind in [
            "",
            "screen-capture",
            "https://example.com",
            "accessibility\0",
        ] {
            assert!(super::request_permission(kind)
                .unwrap_err()
                .starts_with("PERMISSION_KIND:"));
            assert!(super::open_permission_settings(kind)
                .unwrap_err()
                .starts_with("PERMISSION_KIND:"));
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn mac_selection_source_identity_survives_real_swift_rust_swift_json_bridge() {
        // Exact production C ABI and Rust Value parse/reserialization, using
        // generated Date values only. No AX, source application or clipboard.
        let fixture = super::run("selection-source-bridge-fixture", None).unwrap();
        let input = serde_json::json!({
            "sources": fixture["sources"].clone(),
            "legacyLaunchValues": fixture["legacyLaunchValues"].clone(),
        });
        let sources = input["sources"].as_array().unwrap();
        assert!(sources.len() >= 6);
        assert!(sources
            .iter()
            .any(|source| source["launchIdentity"].is_string()));
        assert!(sources
            .iter()
            .any(|source| source["launchIdentity"].is_null()));
        assert!(sources
            .iter()
            .any(|source| source["axWindowToken"].is_string()));
        let result =
            super::run("selection-source-bridge-verify", Some(&input.to_string())).unwrap();
        let diagnostic = &result["diagnostics"];
        assert_eq!(diagnostic["selectionSourceBridgeFixturePassed"], true);
        assert_eq!(diagnostic["exactSourcesMatch"], true);
        assert_eq!(
            diagnostic["sourceCount"].as_u64(),
            Some(sources.len() as u64)
        );
        assert_eq!(diagnostic["selectionRead"], false);
        assert_eq!(diagnostic["clipboardTouched"], false);
        // This reports whether the actual locked parser/Foundation chain also
        // reproduces the old floating-number drift; the fixed string identity
        // must remain exact even if future parser features remove that drift.
        eprintln!(
            "generated selection-source bridge: legacyNumericMismatchCount={}",
            diagnostic["legacyNumericMismatchCount"]
        );

        let index = sources
            .iter()
            .position(|source| {
                source["launchIdentity"].is_string() && source["windowID"].is_number()
            })
            .unwrap();
        for key in ["launchIdentity", "pid", "windowID"] {
            let mut changed = input.clone();
            if key == "launchIdentity" {
                let mut identity = changed["sources"][index][key].as_str().unwrap().to_owned();
                let last = identity.pop().unwrap();
                identity.push(if last == '0' { '1' } else { '0' });
                changed["sources"][index][key] = serde_json::json!(identity);
            } else {
                let value = changed["sources"][index][key].as_u64().unwrap();
                changed["sources"][index][key] = serde_json::json!(value + 1);
            }
            assert!(
                super::run("selection-source-bridge-verify", Some(&changed.to_string())).is_err(),
                "changed {key} must not pass source identity verification"
            );
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn mac_capture_selector_fixture_checks_geometry_without_capturing_the_desktop() {
        let result = super::run("capture-selection-self-test", None).unwrap();
        assert_eq!(result["diagnostics"]["captureSelectionFixturePassed"], true);
        assert_eq!(result["diagnostics"]["screenCaptured"], false);
        assert_eq!(result["diagnostics"]["permissionRequested"], false);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn mac_system_translation_policy_and_cancellation_use_the_production_abi_without_models() {
        let result = super::run("system-translation-self-test", None).unwrap();
        let diagnostic = &result["diagnostics"];
        assert_eq!(diagnostic["systemTranslationPolicyFixturePassed"], true);
        assert_eq!(diagnostic["systemTranslationOutputFixturePassed"], true);
        assert_eq!(diagnostic["systemTranslationOutputFixtureCount"], 19);
        assert_eq!(diagnostic["translationEngineCalled"], false);
        assert_eq!(diagnostic["languageDownloadRequested"], false);
        assert_eq!(
            diagnostic["systemTranslationInstalledRetryFixturePassed"],
            diagnostic["systemTranslationInstalledOnlyFixturePassed"]
        );
        assert!(
            diagnostic["systemTranslationInstalledRetryFixturePassed"] == true
                || diagnostic["systemTranslationInstalledRetryFixtureSkipped"] == true
        );
        assert!(
            diagnostic["systemTranslationCancellationFixturePassed"] == true
                || diagnostic["systemTranslationCancellationFixtureSkipped"] == true
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn mac_screen_permission_policy_never_caches_authority_or_opens_concurrent_requests() {
        let result = super::run("permission-policy-self-test", None).unwrap();
        let diagnostic = &result["diagnostics"];
        assert_eq!(diagnostic["permissionPolicyFixturePassed"], true);
        assert_eq!(diagnostic["permissionRequested"], false);
        assert_eq!(diagnostic["screenCaptured"], false);
        assert_eq!(diagnostic["passiveStatusUsesPreflightOnly"], true);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn mac_permission_preflight_uses_this_process_without_requesting_access() {
        let status = super::permission_status().unwrap();
        assert_eq!(status["identity"], "application-process");
        assert_eq!(status["processId"], std::process::id());
        assert!(status["accessibilityGranted"].is_boolean());
        assert!(status["screenCaptureGranted"].is_boolean());
        assert_eq!(
            status["screenCapturePreflightGranted"],
            status["screenCaptureGranted"]
        );
        assert!(matches!(
            status["screenCaptureState"].as_str(),
            Some("granted" | "unconfirmed")
        ));
        assert!(status.get("screenCaptureRequestState").is_none());
        assert!(status["runningBundledApp"].is_boolean());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn mac_static_entry_runs_real_ocr_and_preserves_unicode_nul_input() {
        // This uses the exact production C ABI and statically linked Swift;
        // it never reads the clipboard, selection or desktop pixels.
        let result = super::run("self-test", Some("回声译\0EchoLingo 🪞")).unwrap();
        let diagnostic = &result["diagnostics"];
        assert_eq!(diagnostic["ocrFixturePassed"], true);
        assert_eq!(diagnostic["pngBase64RoundtripPassed"], true);
        assert_eq!(diagnostic["paragraphGeometryFixturePassed"], true);
        assert_eq!(diagnostic["bridgeInputPassed"], true);
        assert_eq!(
            diagnostic["diagnostics"]["permissions"]["processId"],
            std::process::id()
        );
    }
}

#[cfg(test)]
mod screenshot_initial_action_tests {
    use super::ScreenshotInitialAction;
    #[test]
    fn only_native_screenshot_actions_are_accepted() {
        for action in [
            "select",
            "rectangle",
            "arrow",
            "text",
            "number",
            "pen",
            "highlight",
            "mosaic",
            "solid",
            "crop",
            "copy",
            "save",
            "pin",
        ] {
            let parsed: ScreenshotInitialAction =
                serde_json::from_value(serde_json::json!(action)).unwrap();
            assert_eq!(
                serde_json::to_value(parsed).unwrap(),
                serde_json::json!(action)
            );
        }
        for value in [
            serde_json::Value::Null,
            serde_json::json!("cancel"),
            serde_json::json!("saveAs"),
            serde_json::json!("COPY"),
            serde_json::json!(true),
            serde_json::json!({"copy": true}),
        ] {
            assert!(serde_json::from_value::<ScreenshotInitialAction>(value).is_err());
        }
    }
}
