// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Hands the app's context to the parts that ask Android about the network. They read the
//! interfaces through Java, and without the context a release build aborts.

use jni::JNIEnv;
use jni::objects::{JClass, JObject};
use std::sync::Once;

static INSTALL: Once = Once::new();

/// `to.kala.reach.core.Android.install(context)`, from `Application.onCreate`. It gives us the
/// application's context here.
#[unsafe(no_mangle)]
pub extern "system" fn Java_to_kala_reach_core_Android_keep(
    env: JNIEnv,
    _class: JClass,
    context: JObject,
) {
    INSTALL.call_once(|| {
        let (Ok(vm), Ok(context)) = (env.get_java_vm(), env.new_global_ref(context)) else {
            return;
        };
        // SAFETY: the VM lives as long as the process, and the global reference is never dropped.
        unsafe {
            kr_net::iroh::dns::install_android_jni_context(
                vm.get_java_vm_pointer().cast(),
                context.as_obj().as_raw().cast(),
            );
        }
        std::mem::forget(context);
    });
}
