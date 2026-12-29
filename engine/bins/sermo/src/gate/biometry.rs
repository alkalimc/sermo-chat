//! One fresh LocalAuthentication context per request on a blocking worker.
//! No credential or reusable authentication result crosses the WebView boundary.
#![allow(unsafe_code)]
use crate::native::Language;
use block2::RcBlock;
use objc2::{rc::Retained, runtime::Bool};
use objc2_foundation::{NSError, NSString};
use objc2_local_authentication::{LABiometryType, LAContext, LAPolicy};

const POLICY: LAPolicy = LAPolicy::DeviceOwnerAuthenticationWithBiometrics;

fn context() -> Option<Retained<LAContext>> {
    // SAFETY: a fresh context is owned on this thread. biometryType is
    // meaningful after canEvaluatePolicy. Only offer the sensor we can label.
    unsafe {
        let ctx = LAContext::new();
        ctx.canEvaluatePolicy_error(POLICY).ok()?;
        (ctx.biometryType() == LABiometryType::TouchID).then_some(ctx)
    }
}

pub fn available() -> bool {
    context().is_some()
}

pub fn authenticate() -> bool {
    let Some(ctx) = context() else { return false };
    // macOS supplies the app name before this action in the Touch ID prompt.
    let reason = match Language::panel_language().unwrap_or_default() {
        Language::English => "verify your identity",
        Language::Simplified => "验证您的身份",
        Language::Traditional => "驗證您的身分",
    };
    let (send, receive) = std::sync::mpsc::channel();
    let reply = RcBlock::new(move |success: Bool, _: *mut NSError| {
        let _ = send.send(success.as_bool());
    });
    // SAFETY: the copied block only owns a thread-safe sender, never dereferences
    // the error, and the receiver expiring is harmless. No password fallback.
    unsafe {
        ctx.setLocalizedFallbackTitle(Some(&NSString::from_str("")));
        ctx.evaluatePolicy_localizedReason_reply(POLICY, &NSString::from_str(reason), &reply);
    }
    let accepted = receive
        .recv_timeout(std::time::Duration::from_secs(60))
        .unwrap_or(false);
    // SAFETY: close our own context even after a timeout.
    unsafe { ctx.invalidate() };
    accepted
}
