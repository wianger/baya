//! Hands the JVM and the application `Context` to Rust code that reads
//! Android system state over JNI: iroh's DNS resolver (the active network's
//! DNS servers) and netwatch (interface details). Without it the resolver
//! silently falls back to public DNS servers.
//!
//! `UniFFI` loads this library through JNA (`dlopen`), so `JNI_OnLoad` never
//! runs; Kotlin calls `AndroidContext.install(context)` (which calls
//! `installNative`) once instead, after
//! `System.loadLibrary`.

#![expect(
    unsafe_code,
    reason = "a JNI entry point: raw JNIEnv calls and ndk-context initialization"
)]

use std::ptr::null_mut;
use std::sync::Once;

use jni_sys::{JNI_OK, JNIEnv, JavaVM, jclass, jobject};

static INSTALLED: Once = Once::new();

/// `dev.wianger.cockpit.core.AndroidContext.installNative(Context)`.
///
/// # Safety
/// Called by the JVM with a valid `JNIEnv` for the current thread and a
/// live `Context` reference.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "system" fn Java_dev_wianger_cockpit_core_AndroidContext_installNative(
    env: *mut JNIEnv,
    _class: jclass,
    context: jobject,
) {
    INSTALLED.call_once(|| {
        // SAFETY: `env` is the JVM-provided environment of this thread; its
        // function table is valid for the duration of the call.
        unsafe {
            // Both calls date from JNI 1.2; Android implements 1.6.
            let functions = &**env;
            let mut vm: *mut JavaVM = null_mut();
            if (functions.v1_2.GetJavaVM)(env, &raw mut vm) != JNI_OK {
                return;
            }
            // A global reference keeps the Context valid for the process's
            // lifetime, as ndk-context requires; it is never released.
            let context = (functions.v1_2.NewGlobalRef)(env, context);
            if context.is_null() {
                return;
            }
            ndk_context::initialize_android_context(vm.cast(), context.cast());
        }
    });
}
