//! Audio worker scheduling and floating-point mode, adapted from VODKA v0.7.0.

use std::ffi::c_void;

use windows_sys::Win32::System::Threading::{
    GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_HIGHEST, THREAD_PRIORITY_TIME_CRITICAL,
};

pub(super) fn configure_worker() {
    configure_float_mode();
    set_priority(THREAD_PRIORITY_HIGHEST);
}

pub(super) fn configure_xma() {
    configure_float_mode();
    let realtime = !std::env::var("LARP_AUDIO_PRIORITY")
        .is_ok_and(|value| matches!(value.trim(), "0" | "off"));
    if realtime {
        let critical = set_priority(THREAD_PRIORITY_TIME_CRITICAL);
        let mmcss = crate::host::function("avrt.dll", "AvSetMmThreadCharacteristicsW").is_some_and(
            |address| {
                type Register = unsafe extern "system" fn(*const u16, *mut u32) -> *mut c_void;
                let mut index = 0;
                // SAFETY: this System32 export takes a wide task name and an index.
                // The registration lasts until this decoder thread exits.
                unsafe {
                    let register = std::mem::transmute::<usize, Register>(address);
                    !register(windows_sys::w!("Pro Audio"), &mut index).is_null()
                }
            },
        );
        if !critical {
            set_priority(THREAD_PRIORITY_HIGHEST);
        }
        tracing::info!(critical, mmcss, "XMA decoder: Windows Pro Audio scheduling");
    } else {
        let priority = std::env::var("LARP_XMA_PRIORITY")
            .ok()
            .and_then(|value| value.trim().parse::<i32>().ok())
            .map_or(1, |priority| priority.clamp(-2, 2));
        set_priority(priority);
        tracing::info!(priority, "XMA decoder: thread (LARP_XMA_PRIORITY)");
    }
}

fn set_priority(priority: i32) -> bool {
    // SAFETY: this pseudo-handle refers to the calling thread.
    unsafe { SetThreadPriority(GetCurrentThread(), priority) != 0 }
}

fn configure_float_mode() {
    if std::env::var("LARP_DENORMALS").is_ok_and(|value| value.trim() == "keep") {
        return;
    }
    #[cfg(target_arch = "x86_64")]
    {
        let mut mxcsr = 0u32;
        // SAFETY: x86-64 supports these instructions. Only this thread's
        // flush-to-zero and denormals-are-zero bits are changed.
        unsafe {
            std::arch::asm!("stmxcsr [{ptr}]", ptr = in(reg) &mut mxcsr, options(nostack));
            mxcsr |= 0x8040;
            std::arch::asm!("ldmxcsr [{ptr}]", ptr = in(reg) &mxcsr, options(nostack, readonly));
        }
    }
}
