//! The Metal device, chosen like the D3D12 adapter: by index, by name, or
//! by class (`VICTORY_METAL_ADAPTER`), with the machine's devices listed
//! in `victory config` order.
//!
//! Unlike DXGI there is no software device to fall back on (WARP has no
//! Metal twin); a machine without a usable Metal device has no host, and
//! the run reports that as any other missing platform piece.

use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2_metal::{MTLCopyAllDevices, MTLDevice};


/// The host device. Metal's `MTLDevice` is immutable per process; the
/// D3D12 device's many knobs (debug layer, residency) live elsewhere.
pub struct Device {
    pub(crate) dev: Retained<ProtocolObject<dyn MTLDevice>>,
    pub(crate) unified: bool,
    pub(crate) index: usize,
}

impl Device {
    /// Acquires the host device, honouring `VICTORY_METAL_ADAPTER`.
    pub(crate) fn acquire() -> Option<Device> {
        let devices = MTLCopyAllDevices();
        let all: Vec<Retained<ProtocolObject<dyn MTLDevice>>> = devices.iter().collect();
        if all.is_empty() {
            tracing::warn!("no Metal device in this machine");
            return None;
        }

        let want = std::env::var_os("VICTORY_METAL_ADAPTER");
        let picked = match want.as_ref().and_then(|v| v.to_str()) {
            None => Self::default_pick(&all),
            Some(rule) => Self::picked(&all, rule)?,
        };
        let index = all
            .iter()
            .position(|d| Retained::as_ptr(d) == Retained::as_ptr(picked))? as usize;
        // Metal's validation modes are set through the environment before
        // the first device use, which is as good a moment as any here.
        if std::env::var_os("VICTORY_METAL_VALIDATE").is_some_and(|v| v != "0") {
            // Only Metal's own tools read these; see `man MetalValidation`.
            // SAFETY: no other thread is running (the host is being made
            // on its first use), which is `set_var`'s requirement.
            unsafe {
                std::env::set_var("METAL_API_VALIDATION_MODE", "validated");
                std::env::set_var("METAL_SHADER_VALIDATION", "1");
            }
            tracing::info!("Metal validation on (VICTORY_METAL_VALIDATE)");
        }
        Some(Device {
            unified: picked.hasUnifiedMemory(),
            dev: picked.clone(),
            index,
        })
    }

    /// Without a rule: the discrete card if there is one (the D3D12
    /// side's own default, high-performance over low-power).
    fn default_pick(
        all: &[Retained<ProtocolObject<dyn MTLDevice>>],
    ) -> &Retained<ProtocolObject<dyn MTLDevice>> {
        all.iter()
            .find(|d| !d.isLowPower() && !d.isHeadless())
            .unwrap_or(&all[0])
    }

    /// `VICTORY_METAL_ADAPTER=<rule>`: `low-power`, `headless`, a device
    /// name as `victory config` prints it, or the index in that list.
    fn picked<'a>(
        all: &'a [Retained<ProtocolObject<dyn MTLDevice>>],
        rule: &str,
    ) -> Option<&'a Retained<ProtocolObject<dyn MTLDevice>>> {
        let listed = |what: &str| {
            let names: Vec<String> = all
                .iter()
                .enumerate()
                .map(|(i, d)| format!("[{i}] {}", d.name()))
                .collect();
            crate::metal_fail!(
                "VICTORY_METAL_ADAPTER={what}: the machine has {} device(s): {}",
                all.len(),
                names.join(", ")
            )
        };
        match rule {
            "low-power" => all.iter().find(|d| d.isLowPower()),
            "headless" => all.iter().find(|d| d.isHeadless()),
            _ => {
                if let Ok(i) = rule.parse::<usize>() {
                    return all.get(i);
                }
                all.iter().find(|d| d.name().to_string().eq_ignore_ascii_case(rule))
            }
        }
        .or_else(|| listed(rule))
    }

    /// The device's name, as the logs and `victory config` show it.
    pub fn name(&self) -> String {
        self.dev.name().to_string()
    }

    /// Whether this is an Apple-silicon (unified memory) device, which
    /// decides the resource storage modes (`resources`).
    pub fn unified(&self) -> bool {
        self.unified
    }

    /// Where in the machine's device list this one sits (`victory config`).
    pub fn index(&self) -> usize {
        self.index
    }

    /// The device's registry id, as `VICTORY_D3D12_ADAPTER` names adapters
    /// on Windows (a stable cross-reboot identity).
    pub fn registry_id(&self) -> u64 {
        self.dev.registryID()
    }

    /// How much Metal reports this device holds now (`currentAllocatedSize`),
    /// where the D3D12 side reads the adapter's used memory.
    pub fn allocated_bytes(&self) -> u64 {
        u64::try_from(self.dev.currentAllocatedSize()).unwrap_or(u64::MAX)
    }

    /// The largest one allocation Metal will take from this device
    /// (`maxBufferLength`): the console's big single allocations are
    /// checked against it before they are made.
    pub fn max_buffer_length(&self) -> u64 {
        u64::try_from(self.dev.maxBufferLength()).unwrap_or(u64::MAX)
    }

    /// Whether the device runs our shader targets (MTL GPU families). The
    /// console's programs are SM 5.x-era GFX10; the Apple families that
    /// carry them are Apple7 (M1) and up, with BC textures and
    /// writable-storage textures on macOS.
    pub fn supports_shaders(&self) -> bool {
        use objc2_metal::MTLGPUFamily;
        let families = [
            MTLGPUFamily::Apple7,
            MTLGPUFamily::Apple8,
            MTLGPUFamily::Apple9,
            MTLGPUFamily::Apple10,
            MTLGPUFamily::Mac2,
        ];
        families.iter().any(|f| self.dev.supportsFamily(*f))
    }

    /// The raw device, for the encoders and the layer.
    pub(crate) fn raw(&self) -> &Retained<ProtocolObject<dyn MTLDevice>> {
        &self.dev
    }
}

impl std::fmt::Debug for Device {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Device")
            .field("name", &self.name())
            .field("index", &self.index)
            .field("unified", &self.unified)
            .field("registry_id", &self.registry_id())
            .finish()
    }
}
