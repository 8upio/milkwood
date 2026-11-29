//! Broadcast WAV writer: 24-bit PCM with a `bext` chunk that carries the
//! time the recording started. A DAW can place every file of a session at
//! its original position from that timestamp ("spot to timecode", "move to
//! source time"), so takes and tracks line up without nudging by ear.
//!
//! Layout: RIFF, `bext` (version 1, 602 bytes), `fmt `, `data`. Sizes are
//! 32-bit, so a file ends at 4 GB like any plain WAV.

use anyhow::{Context, Result};
use std::fs::File;
use std::io::{BufWriter, Seek, SeekFrom, Write};
use std::path::Path;

const BEXT_SIZE: u32 = 602;
/// Byte offset of the first sample.
const HEADER_SIZE: u64 = 12 + 8 + BEXT_SIZE as u64 + 8 + 16 + 8;

/// When a recording started, in local time.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StartTime {
    pub year: i32,
    pub month: u32,
    pub day: u32,
    /// Seconds since local midnight, with fraction.
    pub seconds: f64,
}

impl StartTime {
    pub fn now() -> Self {
        use chrono::{Datelike, Timelike};
        let now = chrono::Local::now();
        Self {
            year: now.year(),
            month: now.month(),
            day: now.day(),
            seconds: now.num_seconds_from_midnight() as f64 + now.nanosecond() as f64 * 1e-9,
        }
    }

    /// The BWF time reference: samples since midnight.
    pub fn samples(&self, sample_rate: u32) -> u64 {
        (self.seconds * sample_rate as f64).round() as u64
    }
}

pub struct BwfWriter {
    file: BufWriter<File>,
    data_bytes: u64,
}

fn padded<const N: usize>(text: &str) -> [u8; N] {
    let mut field = [0u8; N];
    let ascii: Vec<u8> = text.bytes().filter(u8::is_ascii).take(N).collect();
    field[..ascii.len()].copy_from_slice(&ascii);
    field
}

impl BwfWriter {
    pub fn create(
        path: &Path,
        channels: u16,
        sample_rate: u32,
        description: &str,
        start: StartTime,
    ) -> Result<Self> {
        let file = File::create(path).with_context(|| format!("creating {}", path.display()))?;
        let mut file = BufWriter::new(file);
        let reference = start.samples(sample_rate);
        let whole = start.seconds as u32;
        let date = format!("{:04}-{:02}-{:02}", start.year, start.month, start.day);
        let time = format!(
            "{:02}:{:02}:{:02}",
            whole / 3600,
            whole / 60 % 60,
            whole % 60
        );

        // Sizes are filled in by `finalize`.
        file.write_all(b"RIFF\0\0\0\0WAVE")?;
        file.write_all(b"bext")?;
        file.write_all(&BEXT_SIZE.to_le_bytes())?;
        file.write_all(&padded::<256>(description))?;
        file.write_all(&padded::<32>("Milkwood"))?; // originator
        file.write_all(&padded::<32>(""))?; // originator reference
        file.write_all(&padded::<10>(&date))?;
        file.write_all(&padded::<8>(&time))?;
        file.write_all(&(reference as u32).to_le_bytes())?;
        file.write_all(&((reference >> 32) as u32).to_le_bytes())?;
        file.write_all(&1u16.to_le_bytes())?; // version
        file.write_all(&[0u8; 64])?; // UMID
        file.write_all(&[0u8; 190])?; // reserved

        let block = channels * 3;
        file.write_all(b"fmt ")?;
        file.write_all(&16u32.to_le_bytes())?;
        file.write_all(&1u16.to_le_bytes())?; // PCM
        file.write_all(&channels.to_le_bytes())?;
        file.write_all(&sample_rate.to_le_bytes())?;
        file.write_all(&(sample_rate * block as u32).to_le_bytes())?;
        file.write_all(&block.to_le_bytes())?;
        file.write_all(&24u16.to_le_bytes())?;
        file.write_all(b"data\0\0\0\0")?;
        Ok(Self {
            file,
            data_bytes: 0,
        })
    }

    /// Writes one sample, a 24-bit value in an `i32`.
    pub fn write_sample(&mut self, sample: i32) -> Result<()> {
        self.file.write_all(&sample.to_le_bytes()[..3])?;
        self.data_bytes += 3;
        Ok(())
    }

    /// Completes the header. Without it the file has no length.
    pub fn finalize(mut self) -> Result<()> {
        if self.data_bytes % 2 == 1 {
            self.file.write_all(&[0])?;
        }
        let data = self.data_bytes.min(u32::MAX as u64 - HEADER_SIZE) as u32;
        let riff = (HEADER_SIZE - 8) as u32 + data + data % 2;
        self.file.seek(SeekFrom::Start(4))?;
        self.file.write_all(&riff.to_le_bytes())?;
        self.file.seek(SeekFrom::Start(HEADER_SIZE - 4))?;
        self.file.write_all(&data.to_le_bytes())?;
        self.file.flush()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_carries_its_start_time_and_reads_back() {
        let path = std::env::temp_dir().join(format!("milkwood-bwf-{}.wav", std::process::id()));
        // 20:15:30.5 at 48 kHz.
        let start = StartTime {
            year: 2026,
            month: 11,
            day: 27,
            seconds: 20.0 * 3600.0 + 15.0 * 60.0 + 30.5,
        };
        let mut writer = BwfWriter::create(&path, 2, 48_000, "Program", start).unwrap();
        let samples = [0, 1, -1, 8_388_607, -8_388_608, 12_345];
        for sample in samples {
            writer.write_sample(sample).unwrap();
        }
        writer.finalize().unwrap();

        // An ordinary WAV reader gets the audio.
        let mut reader = hound::WavReader::open(&path).unwrap();
        assert_eq!(reader.spec().channels, 2);
        assert_eq!(reader.spec().bits_per_sample, 24);
        assert_eq!(reader.spec().sample_rate, 48_000);
        let read: Vec<i32> = reader.samples::<i32>().map(Result::unwrap).collect();
        assert_eq!(read, samples);

        // The bext chunk holds date, time and the sample position.
        let bytes = std::fs::read(&path).unwrap();
        assert_eq!(&bytes[12..16], b"bext");
        let bext = &bytes[20..20 + 602];
        assert_eq!(&bext[..7], b"Program");
        assert_eq!(&bext[256..264], b"Milkwood");
        assert_eq!(&bext[320..330], b"2026-11-27");
        assert_eq!(&bext[330..338], b"20:15:30");
        let low = u32::from_le_bytes(bext[338..342].try_into().unwrap()) as u64;
        let high = u32::from_le_bytes(bext[342..346].try_into().unwrap()) as u64;
        assert_eq!(high << 32 | low, 72_930 * 48_000 + 24_000);
        assert_eq!(bytes.len() as u64, HEADER_SIZE + 18);
        let riff = u32::from_le_bytes(bytes[4..8].try_into().unwrap());
        assert_eq!(riff as usize, bytes.len() - 8);
        let _ = std::fs::remove_file(path);
    }
}
