//! AppKit adapter. UNUserNotificationCenter holds its delegate weakly and
//! delivers callbacks off the UI thread. The only ivar is a thread-safe handle.
#![allow(
    unsafe_code,
    reason = "Implement Apple's notification delegate and typed Objective-C callbacks"
)]

use super::{Banner, Target, activate, permission};
use block2::{DynBlock, RcBlock};
use objc2::{
    AnyThread, DefinedClass, define_class, msg_send,
    rc::Retained,
    runtime::{Bool, ProtocolObject},
};
use objc2_foundation::{NSArray, NSBundle, NSError, NSObject, NSObjectProtocol, NSString, NSURL};
use objc2_user_notifications::*;
use tauri::AppHandle;

define_class!(
    // SAFETY: NSObject has no subclass requirements. All state is Send + Sync.
    #[unsafe(super = NSObject)]
    #[ivars = AppHandle]
    struct NotificationDelegate;

    // SAFETY: The signatures match UNUserNotificationCenterDelegate.
    unsafe impl NSObjectProtocol for NotificationDelegate {}
    unsafe impl UNUserNotificationCenterDelegate for NotificationDelegate {
        #[unsafe(method(userNotificationCenter:didReceiveNotificationResponse:withCompletionHandler:))]
        fn clicked(
            &self,
            _: &UNUserNotificationCenter,
            response: &UNNotificationResponse,
            done: &DynBlock<dyn Fn()>,
        ) {
            // SAFETY: This is the system constant for a tap on the notification.
            if *response.actionIdentifier() == *unsafe { UNNotificationDefaultActionIdentifier } {
                let id = response.notification().request().identifier();
                if let Ok(target) = serde_json::from_str::<Target>(&id.to_string()) {
                    activate(self.ivars(), target);
                }
            }
            done.call(());
        }

        #[unsafe(method(userNotificationCenter:willPresentNotification:withCompletionHandler:))]
        fn present(
            &self,
            _: &UNUserNotificationCenter,
            _: &UNNotification,
            done: &DynBlock<dyn Fn(UNNotificationPresentationOptions)>,
        ) {
            // The shared shell has already checked visibility and quiet hours.
            done.call((
                UNNotificationPresentationOptions::Banner | UNNotificationPresentationOptions::List,
            ));
        }
    }
);

pub(super) fn bundled() -> bool {
    NSBundle::mainBundle().bundleIdentifier().is_some()
}

pub(super) fn install(app: &AppHandle) {
    if !bundled() {
        return;
    }
    let center = UNUserNotificationCenter::currentNotificationCenter();
    let this = NotificationDelegate::alloc().set_ivars(app.clone());
    // SAFETY: Standard NSObject initializer for the allocated subclass.
    let delegate: Retained<NotificationDelegate> = unsafe { msg_send![super(this), init] };
    center.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
    // The delegate must stay alive for the lifetime of the application's center.
    thread_local! { static DELEGATE: std::cell::OnceCell<Retained<NotificationDelegate>> = const { std::cell::OnceCell::new() }; }
    DELEGATE.with(|slot| {
        let _ = slot.set(delegate);
    });

    let handle = app.clone();
    center.requestAuthorizationWithOptions_completionHandler(
        UNAuthorizationOptions::Alert
            | UNAuthorizationOptions::Badge
            | UNAuthorizationOptions::Sound,
        &RcBlock::new(move |granted: Bool, _: *mut NSError| {
            permission(&handle, !granted.as_bool())
        }),
    );
}

pub(super) fn refresh_permission(app: &AppHandle) {
    if !bundled() {
        return;
    }
    let handle = app.clone();
    UNUserNotificationCenter::currentNotificationCenter()
        .getNotificationSettingsWithCompletionHandler(&RcBlock::new(
            move |settings: std::ptr::NonNull<UNNotificationSettings>| {
                // SAFETY: The system retains its settings for the duration of this callback.
                let status = unsafe { settings.as_ref() }.authorizationStatus();
                permission(&handle, status == UNAuthorizationStatus::Denied);
            },
        ));
}

pub(super) fn show(banner: Banner, on_error: impl FnOnce(String) + Send + 'static) {
    let content = UNMutableNotificationContent::new();
    content.setTitle(&NSString::from_str(&banner.title));
    content.setBody(&NSString::from_str(&banner.body));
    // Apple may move the attachment. Give it a disposable copy, never the avatar cache.
    let scratch = banner.image.as_ref().and_then(|_| tempfile::tempdir().ok());
    if let (Some(dir), Some(image)) = (&scratch, &banner.image) {
        let path = dir.path().join("sender.png");
        if std::fs::copy(image, &path).is_ok() {
            let url = NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()));
            // SAFETY: No untyped options dictionary is supplied.
            if let Ok(file) = unsafe {
                UNNotificationAttachment::attachmentWithIdentifier_URL_options_error(
                    &NSString::from_str("sender"),
                    &url,
                    None,
                )
            } {
                content.setAttachments(&NSArray::from_slice(&[&*file]));
            }
        }
    }
    let id = match serde_json::to_string(&banner.target) {
        Ok(id) => NSString::from_str(&id),
        Err(e) => return on_error(e.to_string()),
    };
    let request = UNNotificationRequest::requestWithIdentifier_content_trigger(&id, &content, None);
    let cleanup = std::sync::Mutex::new(Some((scratch, on_error)));
    let complete = RcBlock::new(move |error: *mut NSError| {
        if let Some((_scratch, fail)) = cleanup.lock().unwrap_or_else(|e| e.into_inner()).take() {
            // SAFETY: Apple keeps the optional error alive during this callback.
            if let Some(error) = unsafe { error.as_ref() } {
                fail(error.to_string());
            }
        }
    });
    UNUserNotificationCenter::currentNotificationCenter()
        .addNotificationRequest_withCompletionHandler(&request, Some(&complete));
}
