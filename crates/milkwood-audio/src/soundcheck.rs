//! Automatic soundcheck: listens to a few seconds of speech followed by
//! silence and proposes gain, high-pass, EQ, gate, compressor and de-esser
//! settings, plus plain-language
//! findings about problems no setting can fix.
//!
//! Everything here is classic signal analysis on a recorded buffer; it runs
//! off the audio thread. The spectral targets come from published long-term
//! average speech spectra and are a starting point, to be tuned with real
//! voices and microphones.

use milkwood_engine::biquad::Biquad;
use milkwood_engine::{CompressorParams, DeEsserParams, EqBand, FilterKind, GateParams};

/// How long the user is asked to speak.
pub const SPEAK_SECONDS: f32 = 9.0;
/// How long the user is asked to stay quiet afterwards.
pub const QUIET_SECONDS: f32 = 3.0;

/// Speech level the gain aims for, in dBFS RMS before the fader.
const TARGET_SPEECH_DB: f32 = -20.0;
/// Peaks are kept below this level after the gain.
const PEAK_CEILING_DB: f32 = -3.0;

#[derive(Clone, Debug, PartialEq)]
pub enum Finding {
    NoSpeech,
    Clipping,
    TooQuiet,
    Noisy,
    Hum { hz: u32 },
}

impl Finding {
    /// What to tell the user, in plain words.
    pub fn advice(&self) -> String {
        match self {
            Finding::NoSpeech => "No speech detected. Check that the right input is selected, \
                 then run the check again and speak during the first seconds."
                .into(),
            Finding::Clipping => "The input is clipping. Turn the gain knob on your interface \
                 down a little, then run the check again."
                .into(),
            Finding::TooQuiet => "The signal arrives very quietly. Turn the gain knob on your \
                 interface up, or move closer to the microphone."
                .into(),
            Finding::Noisy => "There is a lot of background noise compared with your voice. \
                 Move closer to the microphone or find a quieter spot."
                .into(),
            Finding::Hum { hz } => format!(
                "Mains hum at {hz} Hz. Check cables and power supplies; a ground loop is the \
                 usual cause."
            ),
        }
    }
}

/// Settings the soundcheck proposes for a channel strip.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Settings {
    pub gain_db: f32,
    pub hpf_hz: f32,
    pub eq: [EqBand; 4],
    pub gate: GateParams,
    pub compressor: CompressorParams,
    pub de_esser: DeEsserParams,
}

#[derive(Clone, Debug)]
pub struct Report {
    /// RMS level of the spoken parts, in dBFS.
    pub speech_db: f32,
    pub peak_db: f32,
    /// RMS level of the quiet parts, in dBFS.
    pub noise_db: f32,
    /// Fundamental of the voice, if one was found.
    pub pitch_hz: Option<f32>,
    pub findings: Vec<Finding>,
    /// `None` if there was nothing to base settings on.
    pub settings: Option<Settings>,
}

/// Analyzes a mono recording of the raw channel input.
pub fn analyze(samples: &[f32], sample_rate: u32) -> Report {
    let rate = sample_rate as f32;
    let frame = (sample_rate as usize / 50).max(1);
    let powers: Vec<f32> = samples.chunks_exact(frame).map(mean_power).collect();
    let levels: Vec<f32> = powers.iter().map(|p| db(*p)).collect();
    let peak = samples.iter().fold(0.0f32, |m, s| m.max(s.abs()));

    let mut report = Report {
        speech_db: -120.0,
        peak_db: db(peak * peak),
        noise_db: -120.0,
        pitch_hz: None,
        findings: Vec::new(),
        settings: None,
    };
    if samples.iter().filter(|s| s.abs() >= 0.999).count() >= 3 {
        report.findings.push(Finding::Clipping);
    }
    // Less than two seconds is not enough to tell speech from silence.
    if levels.len() < 100 {
        report.findings.push(Finding::NoSpeech);
        return report;
    }

    let mut sorted = levels.clone();
    sorted.sort_by(f32::total_cmp);
    let floor = percentile(&sorted, 0.10);
    let loud = percentile(&sorted, 0.95);
    if loud < -70.0 || loud - floor < 12.0 {
        report.findings.push(Finding::NoSpeech);
        return report;
    }
    let threshold = (floor + 6.0).max(loud - 25.0);

    let mean_of = |keep: &dyn Fn(f32) -> bool| {
        let picked: Vec<f32> = powers
            .iter()
            .zip(&levels)
            .filter(|(_, l)| keep(**l))
            .map(|(p, _)| *p)
            .collect();
        db(picked.iter().sum::<f32>() / picked.len().max(1) as f32)
    };
    report.speech_db = mean_of(&|l| l > threshold);
    report.noise_db = mean_of(&|l| l < floor + 3.0);
    let noisy = report.speech_db - report.noise_db < 25.0;
    if report.speech_db < -45.0 {
        report.findings.push(Finding::TooQuiet);
    }
    if noisy {
        report.findings.push(Finding::Noisy);
    }
    if let Some(hz) = hum(samples, &levels, frame, floor, rate) {
        report.findings.push(Finding::Hum { hz });
    }

    let gain = (TARGET_SPEECH_DB - report.speech_db)
        .min(PEAK_CEILING_DB - report.peak_db)
        .clamp(-20.0, 40.0);

    report.pitch_hz = pitch(samples, &levels, frame, threshold, rate);
    // Cut below the voice's fundamental; 80 Hz if no pitch was found.
    let hpf = report
        .pitch_hz
        .map_or(80.0, |f0| (f0 * 0.7).clamp(60.0, 150.0));

    let gain = round_to(gain, 0.5);
    // Levels as the dynamics will see them, after the gain.
    let speech = report.speech_db + gain;
    let noise = report.noise_db + gain;

    // The gate sits just above the room noise, well below the voice. Without
    // enough distance between the two it would chop words, so it stays off.
    let gate = GateParams {
        on: speech - noise >= 20.0,
        threshold_db: round_to((noise + 8.0).min(speech - 15.0), 0.5),
        ..Default::default()
    };
    // The compressor works on peaks, which sit roughly 12 dB above the RMS
    // level of speech: a threshold 4 dB above RMS catches the loud syllables.
    let compressor = CompressorParams {
        on: true,
        threshold_db: round_to(speech + 4.0, 0.5),
        ratio: 3.0,
        makeup_db: 2.0,
        ..Default::default()
    };
    let de_esser = de_esser(samples, &levels, frame, floor, rate, gain);

    report.settings = Some(Settings {
        gain_db: gain,
        hpf_hz: round_to(hpf, 5.0),
        eq: equalize(samples, rate, threshold, noisy),
        gate,
        compressor,
        de_esser,
    });
    report
}

/// Compares the voice's long-term spectrum with a speech reference and
/// corrects half of the difference, within a few dB.
fn equalize(samples: &[f32], rate: f32, threshold: f32, noisy: bool) -> [EqBand; 4] {
    let mut eq = [
        band(FilterKind::LowShelf, 150.0, 0.707),
        band(FilterKind::Peak, 400.0, 0.8),
        band(FilterKind::Peak, 3_500.0, 0.8),
        band(FilterKind::HighShelf, 8_000.0, 0.707),
    ];
    let Some((spectrum, bin_hz)) = speech_spectrum(samples, rate, threshold) else {
        return eq;
    };
    let sum = |lo: f32, hi: f32| -> f32 {
        let a = ((lo / bin_hz).round() as usize).min(spectrum.len());
        let b = ((hi / bin_hz).round() as usize).min(spectrum.len());
        spectrum[a..b].iter().sum::<f32>().max(1e-20)
    };
    // Third-octave band edges, grouped to match the four EQ bands.
    let low = sum(89.0, 281.0);
    let low_mid = sum(281.0, 891.0);
    let mid = sum(891.0, 2_239.0);
    let high_mid = sum(2_239.0, 5_623.0);
    let high = sum(5_623.0, 14_130.0);
    let reference = low_mid + mid;

    // Reference differences in dB, summed from a long-term average speech
    // spectrum. Approximate; see the module comment.
    let correction = |measured: f32, expected: f32| {
        let off = measured - expected;
        if off.abs() < 2.0 {
            0.0
        } else {
            round_to((-off * 0.5).clamp(-4.0, 4.0), 0.5)
        }
    };
    eq[0].gain_db = correction(db(low / reference), -1.8);
    // The low mids are only ever cut: boosting them adds mud.
    eq[1].gain_db = correction(db(low_mid / mid), 8.5).min(0.0);
    eq[2].gain_db = correction(db(high_mid / reference), -14.9);
    // Boosting the top end also boosts hiss, so stay careful there.
    let top = if noisy { 0.0 } else { 3.0 };
    eq[3].gain_db = correction(db(high / reference), -17.0).min(top);
    eq
}

/// Looks for sibilance: short moments where the band above 6 kHz stands far
/// above its usual level. Only then is the de-esser switched on.
fn de_esser(
    samples: &[f32],
    levels: &[f32],
    frame: usize,
    floor: f32,
    rate: f32,
    gain: f32,
) -> DeEsserParams {
    let defaults = DeEsserParams::default();
    let mut filter = Biquad::bypass();
    filter.set(FilterKind::HighPass, rate, defaults.freq_hz, 0.707, 0.0);
    let mut highs: Vec<f32> = samples
        .chunks_exact(frame)
        .zip(levels)
        .filter_map(|(chunk, level)| {
            let power = chunk
                .iter()
                .map(|s| {
                    let h = filter.tick(*s);
                    h * h
                })
                .sum::<f32>()
                / frame as f32;
            (*level > floor + 6.0).then(|| db(power))
        })
        .collect();
    if highs.len() < 50 {
        return defaults;
    }
    highs.sort_by(f32::total_cmp);
    let usual = percentile(&highs, 0.50);
    let loudest = percentile(&highs, 0.99);
    DeEsserParams {
        on: loudest - usual >= 12.0,
        // At the level of the loudest sibilant frames: their peaks sit about
        // 3 dB above it and get turned down.
        threshold_db: round_to(loudest + gain, 0.5),
        ..defaults
    }
}

fn band(kind: FilterKind, freq: f32, q: f32) -> EqBand {
    EqBand {
        kind,
        freq,
        q,
        gain_db: 0.0,
    }
}

/// Average power spectrum of the spoken parts. Returns the spectrum and the
/// width of one bin in Hz.
fn speech_spectrum(samples: &[f32], rate: f32, threshold: f32) -> Option<(Vec<f32>, f32)> {
    const SIZE: usize = 4096;
    let window: Vec<f32> = (0..SIZE)
        .map(|i| 0.5 - 0.5 * (std::f32::consts::TAU * i as f32 / SIZE as f32).cos())
        .collect();
    let mut sum = vec![0.0f32; SIZE / 2];
    let mut frames = 0;
    let (mut re, mut im) = (vec![0.0f32; SIZE], vec![0.0f32; SIZE]);
    let mut start = 0;
    while start + SIZE <= samples.len() {
        let chunk = &samples[start..start + SIZE];
        if db(mean_power(chunk)) > threshold {
            for ((r, s), w) in re.iter_mut().zip(chunk).zip(&window) {
                *r = s * w;
            }
            im.fill(0.0);
            fft(&mut re, &mut im);
            for (acc, (r, i)) in sum.iter_mut().zip(re.iter().zip(&im)) {
                *acc += r * r + i * i;
            }
            frames += 1;
        }
        start += SIZE / 2;
    }
    (frames >= 5).then(|| (sum, rate / SIZE as f32))
}

/// Fundamental frequency of the voice by autocorrelation on the loudest
/// frames, at a reduced sample rate.
fn pitch(samples: &[f32], levels: &[f32], frame: usize, threshold: f32, rate: f32) -> Option<f32> {
    let step = ((rate / 12_000.0).round() as usize).max(1);
    let low_rate = rate / step as f32;
    let min_lag = (low_rate / 300.0) as usize;
    let max_lag = (low_rate / 70.0).ceil() as usize;
    let window = max_lag * 3;
    let span = window - max_lag;

    let mut order: Vec<usize> = (0..levels.len())
        .filter(|&i| levels[i] > threshold)
        .collect();
    order.sort_by(|a, b| levels[*b].total_cmp(&levels[*a]));
    order.truncate(40);

    let mut buf = vec![0.0f32; window];
    let mut scores = vec![0.0f32; max_lag + 1];
    let mut found = Vec::new();
    for index in order {
        let start = index * frame;
        if start + window * step > samples.len() {
            continue;
        }
        for (k, b) in buf.iter_mut().enumerate() {
            let at = start + k * step;
            *b = samples[at..at + step].iter().sum::<f32>() / step as f32;
        }
        let mean = buf.iter().sum::<f32>() / window as f32;
        buf.iter_mut().for_each(|b| *b -= mean);

        let mut best = 0.0f32;
        for lag in min_lag..=max_lag {
            let (mut xy, mut xx, mut yy) = (0.0f32, 0.0f32, 0.0f32);
            for j in 0..span {
                let (x, y) = (buf[j], buf[j + lag]);
                xy += x * y;
                xx += x * x;
                yy += y * y;
            }
            scores[lag] = if xx > 0.0 && yy > 0.0 {
                xy / (xx * yy).sqrt()
            } else {
                0.0
            };
            best = best.max(scores[lag]);
        }
        if best < 0.6 {
            continue;
        }
        // The shortest strong peak is the fundamental; longer lags with the
        // same score are its sub-harmonics.
        let lag = (min_lag + 1..max_lag).find(|&l| {
            scores[l] >= 0.9 * best && scores[l] >= scores[l - 1] && scores[l] >= scores[l + 1]
        });
        if let Some(lag) = lag {
            found.push(low_rate / lag as f32);
        }
    }
    if found.len() < 5 {
        return None;
    }
    found.sort_by(f32::total_cmp);
    Some(found[found.len() / 2])
}

/// Looks for mains hum (50 or 60 Hz and its harmonics) in the longest quiet
/// stretch of the recording.
fn hum(samples: &[f32], levels: &[f32], frame: usize, floor: f32, rate: f32) -> Option<u32> {
    let (mut best, mut run_start) = ((0usize, 0usize), 0usize);
    for i in 0..=levels.len() {
        if i == levels.len() || levels[i] >= floor + 6.0 {
            if i - run_start > best.1 - best.0 {
                best = (run_start, i);
            }
            run_start = i + 1;
        }
    }
    // At least one second, for a frequency resolution of 1 Hz.
    if best.1 - best.0 < 50 {
        return None;
    }
    let quiet = &samples[best.0 * frame..best.1 * frame];
    let power = |freqs: [f32; 3]| -> f64 { freqs.iter().map(|f| goertzel(quiet, *f, rate)).sum() };
    for (hz, on, off) in [
        (50, [50.0, 100.0, 150.0], [75.0, 125.0, 175.0]),
        (60, [60.0, 120.0, 180.0], [90.0, 150.0, 210.0]),
    ] {
        let (on, off) = (power(on), power(off));
        if on > 1e-16 && on > off * 31.6 {
            return Some(hz);
        }
    }
    None
}

/// Power of one frequency in a signal.
fn goertzel(samples: &[f32], freq: f32, rate: f32) -> f64 {
    let coeff = 2.0 * (std::f64::consts::TAU * freq as f64 / rate as f64).cos();
    let (mut s1, mut s2) = (0.0f64, 0.0f64);
    for &x in samples {
        let s0 = x as f64 + coeff * s1 - s2;
        s2 = s1;
        s1 = s0;
    }
    (s1 * s1 + s2 * s2 - coeff * s1 * s2) / (samples.len() as f64).powi(2)
}

/// In-place radix-2 FFT. The length must be a power of two.
fn fft(re: &mut [f32], im: &mut [f32]) {
    let n = re.len();
    let mut j = 0;
    for i in 1..n {
        let mut bit = n >> 1;
        while j & bit != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j ^= bit;
        if i < j {
            re.swap(i, j);
            im.swap(i, j);
        }
    }
    let mut len = 2;
    while len <= n {
        let angle = -std::f32::consts::TAU / len as f32;
        let (wr, wi) = (angle.cos(), angle.sin());
        for start in (0..n).step_by(len) {
            let (mut cr, mut ci) = (1.0f32, 0.0f32);
            for k in 0..len / 2 {
                let (a, b) = (start + k, start + k + len / 2);
                let tr = re[b] * cr - im[b] * ci;
                let ti = re[b] * ci + im[b] * cr;
                re[b] = re[a] - tr;
                im[b] = im[a] - ti;
                re[a] += tr;
                im[a] += ti;
                let next = cr * wr - ci * wi;
                ci = cr * wi + ci * wr;
                cr = next;
            }
        }
        len <<= 1;
    }
}

fn mean_power(block: &[f32]) -> f32 {
    block.iter().map(|s| s * s).sum::<f32>() / block.len().max(1) as f32
}

fn db(power: f32) -> f32 {
    if power <= 1e-12 {
        -120.0
    } else {
        10.0 * power.log10()
    }
}

fn percentile(sorted: &[f32], p: f32) -> f32 {
    sorted[((sorted.len() - 1) as f32 * p).round() as usize]
}

fn round_to(value: f32, step: f32) -> f32 {
    (value / step).round() * step
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: u32 = 48_000;

    /// A voice-like test signal: a harmonic series in syllable-sized bursts
    /// for nine seconds, then three seconds of room noise.
    struct Voice {
        f0: f32,
        /// RMS level of the spoken parts in dBFS.
        level_db: f32,
        noise_db: f32,
        /// Harmonic `k` has amplitude `1 / k^rolloff`.
        rolloff: f32,
        /// Adds a short burst around 8 kHz once per second, like a sharp "s".
        sibilance: bool,
    }

    impl Default for Voice {
        fn default() -> Self {
            Self {
                f0: 120.0,
                level_db: -30.0,
                noise_db: -75.0,
                rolloff: 1.0,
                sibilance: false,
            }
        }
    }

    impl Voice {
        fn render(&self) -> Vec<f32> {
            let rate = RATE as f32;
            let speak = (SPEAK_SECONDS * rate) as usize;
            let total = ((SPEAK_SECONDS + QUIET_SECONDS) * rate) as usize;
            let mut out = vec![0.0f32; total];
            let harmonics = (5_000.0 / self.f0) as usize;
            for (i, s) in out.iter_mut().take(speak).enumerate() {
                let t = i as f32 / rate;
                // Four syllables per second with short gaps.
                let envelope = ((t * 4.0).fract() < 0.7) as u8 as f32;
                let mut v = 0.0;
                for k in 1..=harmonics {
                    let k = k as f32;
                    v += (std::f32::consts::TAU * self.f0 * k * t).sin() / k.powf(self.rolloff);
                }
                *s = v * envelope;
            }
            let voiced: Vec<f32> = out.iter().copied().filter(|s| *s != 0.0).collect();
            let scale = 10f32.powf(self.level_db / 20.0) / mean_power(&voiced).sqrt();
            out.iter_mut().for_each(|s| *s *= scale);
            if self.sibilance {
                let amplitude = 10f32.powf(self.level_db / 20.0);
                for (i, s) in out.iter_mut().take(speak).enumerate() {
                    let t = i as f32 / rate;
                    if (0.72..0.80).contains(&t.fract()) {
                        *s += amplitude
                            * ((std::f32::consts::TAU * 7_500.0 * t).sin()
                                + (std::f32::consts::TAU * 8_300.0 * t).sin());
                    }
                }
            }

            // Deterministic white noise.
            let noise = 10f32.powf(self.noise_db / 20.0) * 3f32.sqrt();
            let mut seed = 0x2545_F491u32;
            for s in out.iter_mut() {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                *s += ((seed >> 8) as f32 / (1u32 << 23) as f32 - 1.0) * noise;
            }
            out
        }
    }

    #[test]
    fn quiet_voice_gets_gain_and_a_matching_high_pass() {
        let report = analyze(&Voice::default().render(), RATE);
        assert!(report.findings.is_empty(), "{:?}", report.findings);
        assert!(
            (report.speech_db + 30.0).abs() < 1.5,
            "{}",
            report.speech_db
        );
        let pitch = report.pitch_hz.expect("pitch");
        assert!((pitch - 120.0).abs() < 4.0, "pitch {pitch}");
        let settings = report.settings.expect("settings");
        assert!(
            (settings.gain_db - 10.0).abs() <= 1.5,
            "{}",
            settings.gain_db
        );
        assert_eq!(settings.hpf_hz, 85.0);
    }

    #[test]
    fn higher_voice_gets_a_higher_high_pass() {
        let report = analyze(
            &Voice {
                f0: 210.0,
                ..Default::default()
            }
            .render(),
            RATE,
        );
        let pitch = report.pitch_hz.expect("pitch");
        assert!((pitch - 210.0).abs() < 8.0, "pitch {pitch}");
        assert_eq!(report.settings.unwrap().hpf_hz, 145.0);
    }

    #[test]
    fn gain_never_pushes_peaks_over_the_ceiling() {
        let report = analyze(&Voice::default().render(), RATE);
        let settings = report.settings.unwrap();
        assert!(report.peak_db + settings.gain_db <= PEAK_CEILING_DB + 0.26);
    }

    #[test]
    fn silence_changes_nothing() {
        let samples = vec![0.0f32; RATE as usize * 12];
        let report = analyze(&samples, RATE);
        assert_eq!(report.findings, vec![Finding::NoSpeech]);
        assert!(report.settings.is_none());
    }

    #[test]
    fn clipping_is_reported() {
        let mut samples = Voice {
            level_db: -6.0,
            ..Default::default()
        }
        .render();
        samples.iter_mut().for_each(|s| *s = s.clamp(-1.0, 1.0));
        let report = analyze(&samples, RATE);
        assert!(report.findings.contains(&Finding::Clipping));
    }

    #[test]
    fn very_low_level_is_reported() {
        let report = analyze(
            &Voice {
                level_db: -55.0,
                noise_db: -95.0,
                ..Default::default()
            }
            .render(),
            RATE,
        );
        assert!(report.findings.contains(&Finding::TooQuiet));
    }

    #[test]
    fn noisy_room_is_reported_and_gets_no_treble_boost() {
        let report = analyze(
            &Voice {
                level_db: -30.0,
                noise_db: -48.0,
                rolloff: 2.0,
                ..Default::default()
            }
            .render(),
            RATE,
        );
        assert!(report.findings.contains(&Finding::Noisy));
        assert!(report.settings.unwrap().eq[3].gain_db <= 0.0);
    }

    #[test]
    fn mains_hum_is_found() {
        let mut samples = Voice::default().render();
        for (i, s) in samples.iter_mut().enumerate() {
            let t = i as f32 / RATE as f32;
            *s += 0.003 * (std::f32::consts::TAU * 50.0 * t).sin()
                + 0.002 * (std::f32::consts::TAU * 100.0 * t).sin();
        }
        let report = analyze(&samples, RATE);
        assert!(
            report.findings.contains(&Finding::Hum { hz: 50 }),
            "{:?}",
            report.findings
        );
        let clean = analyze(&Voice::default().render(), RATE);
        assert!(!clean
            .findings
            .iter()
            .any(|f| matches!(f, Finding::Hum { .. })));
    }

    #[test]
    fn dynamics_follow_the_measured_levels() {
        let report = analyze(&Voice::default().render(), RATE);
        let set = report.settings.unwrap();
        let speech = report.speech_db + set.gain_db;
        let noise = report.noise_db + set.gain_db;
        assert!(set.gate.on);
        assert!(set.gate.threshold_db > noise + 3.0 && set.gate.threshold_db < speech - 10.0);
        assert!(set.compressor.on);
        assert!((set.compressor.threshold_db - (speech + 4.0)).abs() <= 0.5);
        assert!(!set.de_esser.on, "no sibilance in this voice");
    }

    #[test]
    fn gate_stays_off_when_noise_is_close_to_the_voice() {
        let voice = Voice {
            noise_db: -45.0,
            ..Default::default()
        };
        assert!(!analyze(&voice.render(), RATE).settings.unwrap().gate.on);
    }

    #[test]
    fn sibilance_switches_the_de_esser_on() {
        let voice = Voice {
            sibilance: true,
            ..Default::default()
        };
        let de_esser = analyze(&voice.render(), RATE).settings.unwrap().de_esser;
        assert!(de_esser.on);
        assert!(de_esser.threshold_db < -10.0 && de_esser.threshold_db > -40.0);
    }

    #[test]
    fn dull_voice_gets_more_presence_than_a_bright_one() {
        let presence = |rolloff: f32| {
            let voice = Voice {
                rolloff,
                ..Default::default()
            };
            analyze(&voice.render(), RATE).settings.unwrap().eq[2].gain_db
        };
        assert!(presence(2.0) > presence(0.5));
    }
}
