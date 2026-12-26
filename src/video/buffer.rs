//! At most one dequeued buffer per stream, accessed only on the PipeWire thread.
//! Retaining the last update matters on damage-driven sources: there may never
//! be another process event after a change to an otherwise static desktop.
use super::state::Pool;
use crate::{
    Error, Result,
    image::{Format, frame_layout},
};
use pipewire::{
    spa::{
        buffer::{ChunkFlags, Data, DataType},
        param::video::{VideoFormat, VideoInfoRaw},
    },
    stream::Stream,
    sys::pw_buffer,
};
use std::{
    ptr::NonNull,
    time::{Duration, SystemTime},
};

pub(super) enum CopyOutcome {
    Copied {
        #[cfg(feature = "stream")]
        captured_at_ms: u64,
    },
    Skipped,
    PoolFull,
}

struct Pending {
    ptr: NonNull<pw_buffer>,
    arrived: SystemTime,
}

impl Pending {
    fn data(&mut self, info: &VideoInfoRaw) -> Option<(&[u8], i32)> {
        // SAFETY: only constructed by dequeue_raw_buffer. Without RT_PROCESS,
        // process, remove_buffer and the reader are serialized by the same loop.
        // remove_buffer invalidates our handle before PipeWire can unmap it.
        let data = unsafe {
            let spa = self.ptr.as_ref().buffer.as_ref()?;
            if spa.n_datas == 0 {
                return None;
            }
            spa.datas.cast::<Data>().as_mut()?
        };
        if !matches!(data.type_(), DataType::MemPtr | DataType::MemFd)
            || data.as_raw().chunk.is_null()
        {
            return None;
        }
        let chunk = data.chunk();
        if chunk.size() == 0 || chunk.flags().contains(ChunkFlags::CORRUPTED) {
            return None;
        }
        let (offset, len, stride) = (
            chunk.offset() as usize,
            chunk.size() as usize,
            chunk.stride(),
        );
        let size = info.size();
        frame_layout(size.width, size.height, stride, len).ok()?;
        Some((data.data()?.get(offset..offset.checked_add(len)?)?, stride))
    }

    fn release(self, stream: &Stream) {
        // SAFETY: ownership is consumed here. The stream that dequeued this
        // buffer is the only stream passed to this listener's operations.
        unsafe { stream.queue_raw_buffer(self.ptr.as_ptr()) }
    }
}

#[derive(Default)]
pub(super) struct Buffers {
    pending: Option<Pending>,
    count: usize,
    pub received: u64,
    pub changed: bool,
    pub info: VideoInfoRaw,
}

impl Buffers {
    pub fn add(&mut self) {
        self.count += 1;
    }
    pub fn remove(&mut self, ptr: *mut pw_buffer) {
        self.count = self.count.saturating_sub(1);
        if self.pending.as_ref().is_some_and(|p| p.ptr.as_ptr() == ptr) {
            self.pending = None;
        }
    }
    pub fn discard(&mut self, stream: &Stream) {
        if let Some(old) = self.pending.take() {
            old.release(stream);
        }
    }
    pub fn pending(&self) -> bool {
        self.pending.is_some()
    }
    pub fn interval(&self) -> Duration {
        // With a single buffer we must return it immediately for the producer
        // to make progress. Normal pools can spare one until the next read.
        if self.count < 2 {
            Duration::ZERO
        } else {
            Duration::from_secs(1)
        }
    }
    // Return the buffer to requeue. A malformed update must never evict the
    // last complete frame on a damage-driven source.
    fn offer(&mut self, mut next: Pending) -> Option<Pending> {
        if next.data(&self.info).is_none() {
            return Some(next);
        }
        self.received += 1;
        self.pending.replace(next)
    }

    pub fn drain(&mut self, stream: &Stream) {
        // SAFETY: all dequeued buffers are either immediately requeued or
        // tracked until replacement, consumption, pause, removal or shutdown.
        while let Some(ptr) = NonNull::new(unsafe { stream.dequeue_raw_buffer() }) {
            let next = Pending {
                ptr,
                arrived: SystemTime::now(),
            };
            if let Some(old) = self.offer(next) {
                old.release(stream);
            }
        }
    }
    pub fn copy(&mut self, stream: &Stream, pool: &mut Pool) -> Result<CopyOutcome> {
        let mut pending = self
            .pending
            .take()
            .ok_or_else(|| Error::Unavailable("missing video buffer".into()))?;
        let size = self.info.size();
        let arrived = pending.arrived;
        let Some((bytes, stride)) = pending.data(&self.info) else {
            pending.release(stream);
            return Ok(CopyOutcome::Skipped);
        };
        let result = pool.try_publish(|frame| {
            let format = match self.info.format() {
                VideoFormat::BGRA => Format::Bgra,
                VideoFormat::BGRx => Format::Bgrx,
                VideoFormat::RGBA => Format::Rgba,
                VideoFormat::RGBx => Format::Rgbx,
                _ => return Err(Error::Unavailable("unsupported pixel format".into())),
            };
            frame.overwrite(size.width, size.height, format, stride, bytes, arrived)
        });
        pending.release(stream);
        match result? {
            true => {
                #[cfg(feature = "stream")]
                let captured_at_ms = arrived
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_millis() as u64;
                Ok(CopyOutcome::Copied {
                    #[cfg(feature = "stream")]
                    captured_at_ms,
                })
            }
            false => Ok(CopyOutcome::PoolFull),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pipewire::spa::{
        sys::{spa_buffer, spa_chunk, spa_data},
        utils::Rectangle,
    };
    use std::ptr::null_mut;

    #[test]
    fn truncated_chunks_do_not_evict_the_last_complete_buffer() {
        let mut buffers = Buffers::default();
        buffers.info.set_size(Rectangle {
            width: 2,
            height: 2,
        });
        let mut bytes = [0u8; 24];
        let mut chunk = spa_chunk {
            offset: 4,
            size: 20,
            stride: -12,
            flags: 0,
        };
        let mut data = spa_data {
            type_: DataType::MemPtr.as_raw(),
            flags: 0,
            fd: -1,
            mapoffset: 0,
            maxsize: bytes.len() as u32,
            data: bytes.as_mut_ptr().cast(),
            chunk: &raw mut chunk,
        };
        let mut spa = spa_buffer {
            n_metas: 0,
            n_datas: 1,
            metas: null_mut(),
            datas: &raw mut data,
        };
        // SAFETY: pw_buffer contains only raw pointers and integers. Both test
        // descriptors and the backing allocations outlive every offer below.
        let mut valid: pw_buffer = unsafe { std::mem::zeroed() };
        valid.buffer = &raw mut spa;
        let pending = |ptr| Pending {
            ptr,
            arrived: SystemTime::now(),
        };
        let first = NonNull::from(&mut valid);
        assert!(buffers.offer(pending(first)).is_none());
        for (size, stride) in [
            (19, -12),
            (19, 12),
            (20, 7),
            (20, -7),
            (15, 0),
            (21, 8),
            (20, i32::MIN),
        ] {
            let mut bad_chunk = spa_chunk {
                size,
                stride,
                ..chunk
            };
            let mut bad_data = spa_data {
                chunk: &raw mut bad_chunk,
                ..data
            };
            let mut bad_spa = spa_buffer {
                datas: &raw mut bad_data,
                ..spa
            };
            let mut bad = pw_buffer {
                buffer: &raw mut bad_spa,
                ..valid
            };
            let invalid = NonNull::from(&mut bad);
            assert_eq!(buffers.offer(pending(invalid)).unwrap().ptr, invalid);
            assert_eq!(buffers.pending.as_ref().unwrap().ptr, first);
        }
        assert_eq!(buffers.received, 1);
        assert!(
            buffers
                .pending
                .as_mut()
                .unwrap()
                .data(&buffers.info)
                .is_some()
        );
    }
}
