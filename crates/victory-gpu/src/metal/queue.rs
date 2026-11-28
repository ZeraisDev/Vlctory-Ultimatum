//! The Metal command queue: command buffers, their submission counting
//! (the frame meters read these), and fences.
//!
//! Fences are `MTLSharedEvent`s, the one Metal fence both the GPU and the
//! CPU can see. A submission's last command buffer signals the event at
//! its completion (`encodeSignalEvent`); a CPU wait is the event's own
//! `waitUntilSignaledValue`, bounded here like the D3D12 side's waits
//! (`WaitForSingleObject` timeouts) are.

use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2_metal::{MTLCommandBuffer, MTLCommandQueue, MTLDevice, MTLSharedEvent};

use super::{Device, Host};
use std::sync::atomic::Ordering;

/// The host queue. Metal queues run command buffers in order; the D3D12
/// side's many queues (graphics, copy, the second copy queue) fold into
/// this one until the separate-queue work is ported (backlog).
pub struct Queue {
    q: Retained<ProtocolObject<dyn MTLCommandQueue>>,
}

impl Queue {
    pub(crate) fn new(device: &Device) -> Queue {
        // SAFETY: `newCommandQueue` on a live device; nil is a device in a
        // broken state, which is the D3D12 side's device-creation failure.
        let q =  device.raw().newCommandQueue() 
            .unwrap_or_else(|| crate::metal_fail!("Metal would not give a command queue"));
        Queue { q }
    }

    /// A command buffer for this queue's order.
    pub(crate) fn command_buffer(&self) -> Retained<ProtocolObject<dyn MTLCommandBuffer>> {
        // SAFETY: `commandBuffer` on a live queue; nil is the queue's end,
        // which `fail` reports.
         self.q.commandBuffer() 
            .unwrap_or_else(|| crate::metal_fail!("Metal would not give a command buffer"))
    }

    /// Hands a completed command buffer to the GPU, counts it, and runs
    /// `on_done` when the GPU has finished it.
    pub(crate) fn submit(
        host: &Host,
        buffer: &Retained<ProtocolObject<dyn MTLCommandBuffer>>,
        on_done: Option<Box<dyn Fn() + 'static>>,
    ) {
        host.counted_submit();
        let completed = host.as_completed_counter();
        match on_done {
            Some(on_done) => {
                // SAFETY: the block captures an &'static atomic and the
                // boxed closure; it runs on Metal's completion threads.
                let block = block2::RcBlock::new(
                    move |_buf: std::ptr::NonNull<ProtocolObject<dyn MTLCommandBuffer>>| {
                        completed.fetch_add(1, Ordering::Relaxed);
                        on_done();
                    },
                );
                unsafe {
                    buffer.addCompletedHandler(block2::RcBlock::as_ptr(&block));
                }
            }
            None => {
                // SAFETY: as above, without the closure.
                let block = block2::RcBlock::new(
                    move |_buf: std::ptr::NonNull<ProtocolObject<dyn MTLCommandBuffer>>| {
                        completed.fetch_add(1, Ordering::Relaxed);
                    },
                );
                unsafe {
                    buffer.addCompletedHandler(block2::RcBlock::as_ptr(&block));
                }
            }
        }
        // SAFETY: commit on a buffer that was encoded and not committed.
         buffer.commit() ;
    }
}

/// A fence: one shared event and the value the next submission signals.
pub struct Fence {
    event: Retained<ProtocolObject<dyn MTLSharedEvent>>,
    next: u64,
}

impl Fence {
    pub fn new(device: &Device) -> Fence {
        Fence {
            event: device.new_shared_event(),
            next: 1,
        }
    }

    /// The value the next submission will signal.
    pub fn next_value(&self) -> u64 {
        self.next
    }

    /// Records the value a submission just signalled.
    pub fn signalled(&mut self, value: u64) {
        self.next = value.saturating_add(1);
    }

    /// The value the GPU has signalled so far.
    pub fn completed_value(&self) -> u64 {
        self.event.signaledValue()
    }

    /// Waits on the CPU until the fence has reached `value`, at most
    /// `timeout` milliseconds (Metal's own wait; `false` when it runs out,
    /// as the D3D12 side's timed waits do).
    pub fn wait_timeout(&self, value: u64, timeout_ms: u64) -> bool {
        self.event.waitUntilSignaledValue_timeoutMS(value, timeout_ms)
    }
}

impl Device {
    /// A new shared event, the fence primitive.
    pub(crate) fn new_shared_event(&self) -> Retained<ProtocolObject<dyn MTLSharedEvent>> {
        self.raw()
            .newSharedEvent()
            .unwrap_or_else(|| crate::metal_fail!("Metal would not give a shared event"))
    }
}

impl Host {
    /// The completion counter the submission path adds to (a `&'static`
    /// atomic, so completion blocks can outlive borrows of the host).
    pub(crate) fn as_completed_counter(&self) -> &'static std::sync::atomic::AtomicU64 {
        // SAFETY: the host is a process-global (see `presenter`).
        let static_host: &'static Host = unsafe { &*(std::ptr::from_ref(self)) };
        &static_host.completed
    }
}
