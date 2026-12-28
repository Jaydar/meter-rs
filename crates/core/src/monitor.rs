use tracing::error;
use windows::Win32::System::Threading::{GetCurrentProcess, GetCurrentThread, GetProcessAffinityMask, SetThreadAffinityMask, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL};

pub fn configure_monitor_thread() {
    unsafe {
        let thread = GetCurrentThread();
        if let Err(err) = SetThreadPriority(thread, THREAD_PRIORITY_BELOW_NORMAL) {
            error!("SetThreadPriority failed: {err}");
        }
        let (mut allowed, mut system) = (0, 0);
        if let Err(err) = GetProcessAffinityMask(GetCurrentProcess(), &mut allowed, &mut system) {
            error!("GetProcessAffinityMask failed: {err}");
        } else if allowed != 0 && SetThreadAffinityMask(thread, 1usize << (usize::BITS - 1 - allowed.leading_zeros())) == 0 {
            error!("SetThreadAffinityMask failed: {}", windows::core::Error::from_thread());
        }
    }
}
