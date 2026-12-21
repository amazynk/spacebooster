//! Lowering a walking thread's priority, for walks that must not take the machine from what
//! the user is doing (the space map's, while the window draws and the search runs).

/// Lower the calling thread's priority: macOS's "utility" QoS class, a nice value of 10 on
/// Linux, nothing elsewhere. Meant for a thread pool's start handler.
#[allow(unsafe_code)]
pub fn background_priority() {
    #[cfg(target_os = "macos")]
    // SAFETY: `pthread_set_qos_class_self_np` changes only the calling thread's scheduling
    // class; it takes no pointers, and a failure leaves the thread as it was.
    unsafe {
        libc::pthread_set_qos_class_self_np(libc::qos_class_t::QOS_CLASS_UTILITY, 0);
    }
    #[cfg(target_os = "linux")]
    // SAFETY: `setpriority(PRIO_PROCESS, 0, 10)` raises the nice value of the calling thread
    // (Linux applies it per thread); it takes no pointers, and a failure changes nothing.
    unsafe {
        libc::setpriority(libc::PRIO_PROCESS, 0, 10);
    }
}
