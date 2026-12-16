//! `android.hardware.audio.core.StreamDescriptor` as a parcelable: the queues and buffer sizes the HAL hands to the
//! client when a stream is opened (`StreamContext::fillDescriptor`).

use rbbinder::status::{BAD_VALUE, UNEXPECTED_NULL};
use rbbinder::{PResult, Parcel};

use crate::fmq::MqDescriptor;
use crate::types::MmapBufferDescriptor;

/// `StreamDescriptor.AudioBuffer` (a union): the data FMQ, or (deprecated) an MMap buffer.
#[derive(Debug)]
pub enum AudioBuffer {
    Fmq(MqDescriptor),
    Mmap(MmapBufferDescriptor),
}

/// `StreamDescriptor { MQDescriptor<Command, SynchronizedReadWrite> command; MQDescriptor<Reply, SynchronizedReadWrite> reply;
/// int frameSizeBytes; long bufferSizeFrames; AudioBuffer audio; }`
#[derive(Debug)]
pub struct StreamDescriptor {
    pub command: MqDescriptor,
    pub reply: MqDescriptor,
    pub frame_size_bytes: i32,
    pub buffer_size_frames: i64,
    pub audio: AudioBuffer,
}

impl StreamDescriptor {
    /// Writes the parcelable (size word, no non-null marker).
    pub fn write_to_parcel(&self, p: &mut Parcel) -> PResult<()> {
        let start = p.begin_parcelable();
        self.command.write_typed(p)?;
        self.reply.write_typed(p)?;
        p.write_i32(self.frame_size_bytes);
        p.write_i64(self.buffer_size_frames);
        // audio: a union, a parcelable-typed field: marker, tag, the value (itself a parcelable with a marker)
        p.write_i32(1);
        match &self.audio {
            AudioBuffer::Fmq(d) => {
                p.write_i32(0);
                d.write_typed(p)?;
            }
            AudioBuffer::Mmap(m) => {
                p.write_i32(1);
                p.write_i32(1);
                m.write(p)?;
            }
        }
        p.end_parcelable(start);
        Ok(())
    }

    pub fn read_from_parcel(p: &mut Parcel) -> PResult<StreamDescriptor> {
        let end = p.read_parcelable_end()?.ok_or(UNEXPECTED_NULL)?;
        let nn = |p: &mut Parcel| -> PResult<()> {
            if p.read_i32()? == 0 { Err(UNEXPECTED_NULL) } else { Ok(()) }
        };
        nn(p)?;
        let command = MqDescriptor::read_from_parcel(p)?;
        nn(p)?;
        let reply = MqDescriptor::read_from_parcel(p)?;
        let frame_size_bytes = p.read_i32()?;
        let buffer_size_frames = p.read_i64()?;
        nn(p)?;
        let audio = match p.read_i32()? {
            0 => {
                nn(p)?;
                AudioBuffer::Fmq(MqDescriptor::read_from_parcel(p)?)
            }
            1 => {
                nn(p)?;
                AudioBuffer::Mmap(MmapBufferDescriptor::read(p)?)
            }
            _ => return Err(BAD_VALUE),
        };
        p.skip_to(end)?;
        Ok(StreamDescriptor { command, reply, frame_size_bytes, buffer_size_frames, audio })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::worker::StreamQueues;

    #[test]
    fn roundtrip_and_layout() {
        let q = StreamQueues::create(3840).unwrap();
        let d = StreamDescriptor {
            command: q.command.dupe_desc().unwrap(),
            reply: q.reply.dupe_desc().unwrap(),
            frame_size_bytes: 4,
            buffer_size_frames: 960,
            audio: AudioBuffer::Fmq(q.data.dupe_desc().unwrap()),
        };
        let mut p = Parcel::new();
        d.write_to_parcel(&mut p).unwrap();
        // the three queues' fds are in the parcel
        assert!(p.has_file_descriptors());
        let total = p.data_size() as i32;
        assert_eq!(i32::from_le_bytes(p.data()[0..4].try_into().unwrap()), total, "size word = whole parcelable");
        assert_eq!(i32::from_le_bytes(p.data()[4..8].try_into().unwrap()), 1, "command: non-null");
        p.rewind();
        let back = StreamDescriptor::read_from_parcel(&mut p).unwrap();
        assert_eq!((back.frame_size_bytes, back.buffer_size_frames), (4, 960));
        assert_eq!(back.command.quantum, 8);
        assert_eq!(back.reply.quantum, 56);
        match back.audio {
            AudioBuffer::Fmq(m) => {
                assert_eq!(m.quantum, 1);
                assert_eq!(m.grantors[2].extent, 3840);
                assert_eq!(m.grantors.len(), 3);
            }
            _ => panic!("fmq"),
        }
        assert_eq!(p.data_avail(), 0);
    }
}
