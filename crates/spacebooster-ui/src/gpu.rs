//! Picking the renderer: femtovg on wgpu when the platform's own GPU API (Vulkan, Metal,
//! Direct3D 12) has a device, Slint's software renderer otherwise.
//!
//! The device is made on a helper thread that starts first thing, so the driver's setup time
//! overlaps the rest of startup. `SPACEBOOSTER_RENDERER=software` skips the GPU entirely (remote
//! desktops, broken drivers, CI).

use std::{
    pin::pin,
    sync::{OnceLock, mpsc},
    task::{Context, Poll, Waker},
    thread,
    time::Duration,
};

use slint::wgpu_30::{WGPUConfiguration, wgpu};

/// `SPACEBOOSTER_RENDERER=software` draws in software.
pub const RENDERER_ENV: &str = "SPACEBOOSTER_RENDERER";

/// A driver that hasn't produced a device by then is treated as broken.
const PATIENCE: Duration = Duration::from_secs(4);

/// Slint releases its GPU handles from a thread-local destructor at exit, after wgpu's own
/// thread-locals are gone; a last drop of the queue there aborts. A clone held in a static is
/// never dropped, so that last drop never happens there.
static HELD: OnceLock<(wgpu::Device, wgpu::Queue)> = OnceLock::new();

struct Parts {
    instance: wgpu::Instance,
    adapter: wgpu::Adapter,
    device: wgpu::Device,
    queue: wgpu::Queue,
}

/// GPU setup in progress.
#[derive(Debug)]
pub struct GpuSetup(Option<mpsc::Receiver<Option<Parts>>>);

impl std::fmt::Debug for Parts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Parts").field("adapter", &self.adapter.get_info().name).finish_non_exhaustive()
    }
}

/// Whether the environment asks for software rendering.
pub fn software_requested() -> bool {
    std::env::var(RENDERER_ENV).is_ok_and(|v| v.trim().eq_ignore_ascii_case("software"))
}

impl GpuSetup {
    /// Start making a device on a helper thread.
    pub fn start() -> Self {
        if software_requested() {
            return Self(None);
        }
        let (tx, rx) = mpsc::sync_channel(1);
        let started = thread::Builder::new().name("spacebooster-gpu".into()).spawn(move || {
            let _ = tx.send(make_device());
        });
        Self(started.is_ok().then_some(rx))
    }

    /// Choose Slint's renderer: wgpu with the device made, or software.
    pub fn select_renderer(self) -> Result<&'static str, slint::PlatformError> {
        let parts = self.0.and_then(|rx| rx.recv_timeout(PATIENCE).ok()).flatten();
        if let Some(Parts { instance, adapter, device, queue }) = parts {
            let _ = HELD.set((device.clone(), queue.clone()));
            let chosen = slint::BackendSelector::new()
                .renderer_name("femtovg-wgpu".into())
                .require_wgpu_30(WGPUConfiguration::Manual { instance, adapter, device, queue })
                .select();
            if chosen.is_ok() {
                return Ok("femtovg-wgpu");
            }
        }
        slint::BackendSelector::new().renderer_name("software".into()).select()?;
        Ok("software")
    }
}

/// Slint's device and queue, when it draws with wgpu (for the effects layer, which must draw
/// on the same device).
pub fn shared() -> Option<(wgpu::Device, wgpu::Queue)> {
    HELD.get().cloned()
}

/// A device of this machine's own, for tests that draw on the GPU.
#[cfg(test)]
pub(crate) fn test_device() -> Option<(wgpu::Device, wgpu::Queue)> {
    make_device().map(|p| (p.device, p.queue))
}

fn make_device() -> Option<Parts> {
    // Only the platform's native API: asking for every backend also starts OpenGL, which is slow
    // to initialise and which the software renderer beats on machines that only have that.
    let backends = wgpu::Backends::from_env().unwrap_or(wgpu::Backends::PRIMARY) & wgpu::Backends::PRIMARY;
    if backends.is_empty() {
        return None;
    }
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
        backends,
        flags: wgpu::InstanceFlags::empty().with_env(),
        backend_options: wgpu::BackendOptions::from_env_or_default(),
        memory_budget_thresholds: wgpu::MemoryBudgetThresholds::default(),
        display: None,
    });
    let adapter = now(wgpu::util::initialize_adapter_from_env_or_default(&instance, None))?.ok()?;
    // Software adapters (llvmpipe, WARP) lose to Slint's own software renderer, which only
    // redraws what changed.
    if adapter.get_info().device_type == wgpu::DeviceType::Cpu {
        return None;
    }
    let descriptor = wgpu::DeviceDescriptor {
        label: Some("spacebooster"),
        required_limits: wgpu::Limits::downlevel_webgl2_defaults().using_resolution(adapter.limits()),
        memory_hints: wgpu::MemoryHints::MemoryUsage,
        ..wgpu::DeviceDescriptor::default()
    };
    let (device, queue) = now(adapter.request_device(&descriptor))?.ok()?;
    Some(Parts { instance, adapter, device, queue })
}

/// Native wgpu completes these futures at once; anything still pending counts as unavailable.
fn now<F: Future>(future: F) -> Option<F::Output> {
    match pin!(future).poll(&mut Context::from_waker(Waker::noop())) {
        Poll::Ready(v) => Some(v),
        Poll::Pending => None,
    }
}
