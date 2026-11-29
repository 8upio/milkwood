//! Sample-rate conversion for file playback: a windowed-sinc interpolator
//! with a fixed ratio. Files are not clocks, so nothing here adapts; the
//! clock bridge has the drift-following resampler.

use std::f64::consts::PI;

/// Input samples on each side of an output sample.
const HALF: usize = 16;
const TAPS: usize = 2 * HALF;
/// Filter phases between two input samples; values between phases are
/// interpolated linearly.
const PHASES: usize = 256;

/// Zeroth-order modified Bessel function, for the Kaiser window.
fn bessel_i0(x: f64) -> f64 {
    let (mut sum, mut term, mut k) = (1.0, 1.0, 1.0);
    while term > 1e-12 * sum {
        term *= (x / (2.0 * k)).powi(2);
        sum += term;
        k += 1.0;
    }
    sum
}

pub struct Resampler {
    channels: usize,
    /// Input frames per output frame.
    step: f64,
    /// `PHASES + 1` rows of `TAPS` coefficients.
    table: Vec<f32>,
    /// Interleaved input not yet fully used, with `HALF - 1` frames of
    /// history in front.
    buffer: Vec<f32>,
    /// Position of the next output frame, in frames from the buffer's start.
    position: f64,
    bypass: bool,
}

impl Resampler {
    pub fn new(channels: usize, from_rate: u32, to_rate: u32) -> Self {
        let step = from_rate as f64 / to_rate as f64;
        // When going down, the filter must also remove what the lower rate
        // cannot carry.
        let cutoff = (1.0 / step).min(1.0) * 0.96;
        let beta = 9.0;
        let mut table = vec![0.0f32; (PHASES + 1) * TAPS];
        for phase in 0..=PHASES {
            let fraction = phase as f64 / PHASES as f64;
            let row = &mut table[phase * TAPS..(phase + 1) * TAPS];
            let mut sum = 0.0;
            for (tap, value) in row.iter_mut().enumerate() {
                // Distance of this input sample from the output position.
                let x = tap as f64 - (HALF as f64 - 1.0) - fraction;
                let sinc = if x.abs() < 1e-9 {
                    cutoff
                } else {
                    (PI * cutoff * x).sin() / (PI * x)
                };
                let reach = (x / HALF as f64).clamp(-1.0, 1.0);
                let window = bessel_i0(beta * (1.0 - reach * reach).sqrt()) / bessel_i0(beta);
                *value = (sinc * window) as f32;
                sum += sinc * window;
            }
            // Unity gain at DC for every phase, so levels do not ripple.
            for value in row.iter_mut() {
                *value = (*value as f64 / sum) as f32;
            }
        }
        let mut resampler = Self {
            channels,
            step,
            table,
            buffer: Vec::new(),
            position: 0.0,
            bypass: from_rate == to_rate,
        };
        resampler.reset();
        resampler
    }

    /// Forgets all input, as after a seek.
    pub fn reset(&mut self) {
        self.buffer.clear();
        self.buffer.resize((HALF - 1) * self.channels, 0.0);
        self.position = (HALF - 1) as f64;
    }

    /// Converts interleaved `input` and appends the result to `out`.
    pub fn process(&mut self, input: &[f32], out: &mut Vec<f32>) {
        if self.bypass {
            out.extend_from_slice(input);
            return;
        }
        self.buffer.extend_from_slice(input);
        let frames = self.buffer.len() / self.channels;
        // An output frame at `position` needs the input frames from
        // `floor - (HALF - 1)` to `floor + HALF`.
        while (self.position as usize) + HALF < frames {
            let whole = self.position as usize;
            let scaled = (self.position - whole as f64) * PHASES as f64;
            let phase = scaled as usize;
            let blend = (scaled - phase as f64) as f32;
            let a = &self.table[phase * TAPS..(phase + 1) * TAPS];
            let b = &self.table[(phase + 1) * TAPS..(phase + 2) * TAPS];
            let first = whole - (HALF - 1);
            for channel in 0..self.channels {
                let mut sum = 0.0f32;
                for tap in 0..TAPS {
                    let coefficient = a[tap] + (b[tap] - a[tap]) * blend;
                    sum += self.buffer[(first + tap) * self.channels + channel] * coefficient;
                }
                out.push(sum);
            }
            self.position += self.step;
        }
        // Drop the input that no later output frame needs.
        let keep_from = (self.position as usize)
            .saturating_sub(HALF - 1)
            .min(frames);
        self.buffer.drain(..keep_from * self.channels);
        self.position -= keep_from as f64;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(hz: f64, rate: u32, frames: usize) -> Vec<f32> {
        (0..frames)
            .map(|i| (0.5 * (2.0 * PI * hz * i as f64 / rate as f64).sin()) as f32)
            .collect()
    }

    /// Level of `hz` in the signal, and of everything else.
    fn split(signal: &[f32], hz: f64, rate: u32) -> (f64, f64) {
        let (mut re, mut im, mut power) = (0.0, 0.0, 0.0);
        for (i, s) in signal.iter().enumerate() {
            let phase = 2.0 * PI * hz * i as f64 / rate as f64;
            re += *s as f64 * phase.cos();
            im += *s as f64 * phase.sin();
            power += (*s as f64).powi(2);
        }
        let n = signal.len() as f64;
        let amplitude = 2.0 * (re * re + im * im).sqrt() / n;
        let rest = (power / n - amplitude * amplitude / 2.0).max(0.0).sqrt();
        (amplitude, rest)
    }

    #[test]
    fn a_tone_keeps_its_pitch_and_level_in_both_directions() {
        for (from, to) in [(44_100, 48_000), (48_000, 44_100), (96_000, 48_000)] {
            let mut resampler = Resampler::new(1, from, to);
            let mut out = Vec::new();
            // In uneven pieces, like decoded packets.
            for chunk in tone(1000.0, from, from as usize).chunks(1153) {
                resampler.process(chunk, &mut out);
            }
            let expected = to as usize;
            assert!(
                out.len().abs_diff(expected) < 40,
                "{from}->{to}: {} frames",
                out.len()
            );
            // A whole number of cycles, so the measurement itself is exact.
            let cycles = to as usize / 100;
            let length = (out.len() - 4000) / cycles * cycles;
            let (level, rest) = split(&out[2000..2000 + length], 1000.0, to);
            assert!((level - 0.5).abs() < 0.005, "{from}->{to}: level {level}");
            assert!(rest < 0.0005, "{from}->{to}: distortion {rest}");
        }
    }

    #[test]
    fn frequencies_above_the_new_limit_are_removed() {
        // 30 kHz cannot exist at 48 kHz and must not fold down.
        let mut resampler = Resampler::new(1, 96_000, 48_000);
        let mut out = Vec::new();
        resampler.process(&tone(30_000.0, 96_000, 96_000), &mut out);
        let rms = (out.iter().map(|s| (*s as f64).powi(2)).sum::<f64>() / out.len() as f64).sqrt();
        assert!(rms < 0.002, "alias level {rms}");
    }

    #[test]
    fn stereo_channels_stay_apart() {
        let mut resampler = Resampler::new(2, 44_100, 48_000);
        let left = tone(440.0, 44_100, 20_000);
        let input: Vec<f32> = left.iter().flat_map(|s| [*s, 0.0]).collect();
        let mut out = Vec::new();
        resampler.process(&input, &mut out);
        assert!(out.chunks(2).all(|frame| frame[1] == 0.0));
        assert!(out.chunks(2).any(|frame| frame[0].abs() > 0.4));
    }
}
