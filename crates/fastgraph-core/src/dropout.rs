//! Tells audio lost or repeated during a sweep from a clock that merely runs at another speed.
//!
//! Both move the two sweep markers against each other, so the drift alone cannot tell them
//! apart: a Bluetooth headphone emptying its buffer plays a steady 0.3 % fast, as much as 1024
//! lost samples add to a 6 s sweep. The arrival times inside the sweep can. With the drift
//! resampled away, every frequency arrives at the same moment when the whole sweep ran at one
//! speed, and slides by a millisecond or two when the speed changed gradually. Lost or repeated
//! audio is a step: the frequencies after it arrive that much earlier or later than those
//! before it.
//!
//! What a Bluetooth link or noise canceling adds stays below the limits. A constant delay moves
//! both markers and every frequency alike. A separate clock is the drift itself. A buffer kept
//! level by playing slightly faster or slower is the gradual slide. A concealed packet is
//! replaced by as much audio, so nothing after it moves. Noise canceling filters the sound,
//! which delays some frequencies by a millisecond or so.

use realfft::RealFftPlanner;
use realfft::num_complex::Complex;

use crate::deconv::ImpulseResponse;
use crate::distortion::ANALYSIS_RATES;

/// The largest drift two ordinary audio clocks explain; nothing is checked up to here. Each is
/// within about 100 ppm of its nominal rate.
pub const MAX_CLOCK_DRIFT_PPM: f64 = 350.0;
/// Arrival times this far apart within two bands (2/3 octave) are a step. A gradual speed change
/// stays below 1 ms, and one lost block of 256 samples at 48 kHz (5.3 ms) is above it.
const MAX_STEP_SECONDS: f64 = 0.004;
/// Arrival times this far apart over the whole range are no gradual change either: a real
/// Bluetooth headphone reached 1.8 ms in a 6 s sweep. This finds a longer loss outside
/// [`BAND_LO_HZ`]`..=`[`BAND_HI_HZ`], which leaves only a slope inside it.
const MAX_SPREAD_SECONDS: f64 = 0.008;

/// The bands' centres. Below 200 Hz a headphone's own delay differs by milliseconds between
/// neighbouring bands.
const BAND_LO_HZ: f64 = 200.0;
const BAND_HI_HZ: f64 = 12_800.0;
const BANDS_PER_OCTAVE: f64 = 3.0;
/// Standard deviation of a band's Gaussian weight, in octaves (1/3 octave wide at half height).
const BAND_SIGMA_OCTAVES: f64 = 1.0 / 3.0 / 2.355;
/// The arrivals are looked for within ± this of the main peak: well inside the second
/// harmonic's lead over it (0.27 s for the shortest sweep).
const SEARCH_SECONDS: f64 = 0.2;
/// A band counts only if its arrival stands this far above its median envelope; the largest of
/// plain noise stays below 4×.
const MIN_PEAK_RATIO: f32 = 8.0;
/// Fewer bands than this give no verdict.
const MIN_BANDS: usize = 10;

/// Whether the sweep behind `ir`, a long IR (see [`crate::deconv::long_ir`]) with `drift_ppm`
/// resampled away, shows that audio was lost or repeated on its way. `false` whenever a
/// different clock, a Bluetooth link or noise canceling could explain the timing, or the IR is
/// too noisy to tell, so it does not prove a sweep whole: a small loss, or one that cancels
/// another clock's drift, goes unnoticed.
pub fn audio_dropped(ir: &ImpulseResponse, drift_ppm: f64) -> bool {
    drift_ppm.abs() > MAX_CLOCK_DRIFT_PPM
        && ANALYSIS_RATES.contains(&ir.rate)
        && jumps(&arrivals(ir))
}

/// Whether the arrival times of neighbouring bands, `None` for one lost in the noise, differ by
/// more than a gradual speed change can explain.
fn jumps(arrivals: &[Option<f64>]) -> bool {
    let clear = arrivals.iter().flatten();
    if clear.clone().count() < MIN_BANDS {
        return false;
    }
    let step = (1..=2).any(|gap| {
        let pairs = arrivals.iter().zip(&arrivals[gap..]);
        pairs
            .filter_map(|(a, b)| Some(((*a)? - (*b)?).abs()))
            .any(|apart| apart > MAX_STEP_SECONDS)
    });
    let (first, last) = clear.fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), &t| {
        (lo.min(t), hi.max(t))
    });
    step || last - first > MAX_SPREAD_SECONDS
}

/// The arrival time in seconds of each band, lowest first: the peak of the band's envelope
/// around the main peak. `None` for a band that does not stand out of the noise.
fn arrivals(ir: &ImpulseResponse) -> Vec<Option<f64>> {
    let fs = f64::from(ir.rate);
    let reach = (SEARCH_SECONDS * fs).round() as usize;
    let from = ir.peak.saturating_sub(reach);
    let to = ir.peak.saturating_add(reach).min(ir.samples.len());
    let Some(around) = ir.samples.get(from..to).filter(|s| s.len() > 1) else {
        return Vec::new();
    };
    // Twice as long, so a band's response does not wrap from one end to the other.
    let n = (2 * around.len()).next_power_of_two();
    let mut planner = RealFftPlanner::<f64>::new();
    let forward = planner.plan_fft_forward(n);
    let inverse = planner.plan_fft_inverse(n);
    let mut input = forward.make_input_vec();
    for (d, &s) in input.iter_mut().zip(around) {
        *d = f64::from(s);
    }
    let mut spectrum = forward.make_output_vec();
    forward
        .process(&mut input, &mut spectrum)
        .expect("buffer sizes match the plan");

    let bands = ((BAND_HI_HZ / BAND_LO_HZ).log2() * BANDS_PER_OCTAVE).round() as usize;
    let mut band = inverse.make_input_vec();
    let mut out = inverse.make_output_vec();
    // The band's signal, turned by `turn`: by 1 and by −i for the two parts of its envelope.
    let mut part = |centre: f64, turn: Complex<f64>| {
        for (k, (b, s)) in band.iter_mut().zip(&spectrum).enumerate() {
            let octaves = (k as f64 * fs / n as f64 / centre).log2();
            *b = s * turn * (-0.5 * (octaves / BAND_SIGMA_OCTAVES).powi(2)).exp();
        }
        // realfft rejects a non-zero imaginary part in the DC and Nyquist bins.
        let last = band.len() - 1;
        band[0].im = 0.0;
        band[last].im = 0.0;
        inverse
            .process(&mut band, &mut out)
            .expect("buffer sizes match the plan");
        out[..around.len()].to_vec()
    };
    (0..=bands)
        .map(|i| BAND_LO_HZ * (i as f64 / BANDS_PER_OCTAVE).exp2())
        .map(|centre| {
            let re = part(centre, Complex::new(1.0, 0.0));
            let im = part(centre, Complex::new(0.0, -1.0));
            let envelope: Vec<f32> = re
                .iter()
                .zip(&im)
                .map(|(a, b)| a.hypot(*b) as f32)
                .collect();
            let (at, &peak) = envelope
                .iter()
                .enumerate()
                .max_by(|a, b| a.1.total_cmp(b.1))?;
            let mut sorted = envelope.clone();
            let (_, median, _) = sorted.select_nth_unstable_by(envelope.len() / 2, f32::total_cmp);
            (peak > MIN_PEAK_RATIO * *median).then_some(at as f64 / fs)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::deconv::testutil::{biquad_peak, played_at, white_noise};
    use crate::deconv::{deconvolve, long_ir, resample};
    use crate::detect::{Capture, DetectEvent, Detector};
    use crate::signal::{SweepLength, expected_spacing, sweep_stimulus};

    const RATE: u32 = 48_000;
    const LENGTHS: [SweepLength; 3] = [SweepLength::Short, SweepLength::Normal, SweepLength::Long];

    /// The sweep of `length` through a headphone with a bass resonance and a treble peak.
    fn headphone(length: SweepLength) -> Vec<f32> {
        let mut bass = biquad_peak(110.0, 5.0, 1.0, RATE);
        let mut treble = biquad_peak(6000.0, 8.0, 3.0, RATE);
        let played = sweep_stimulus(length, RATE).samples;
        played.into_iter().map(|v| treble(bass(v))).collect()
    }

    /// The capture of `played`, over noise at −70 dBFS.
    fn capture(played: &[f32], length: SweepLength) -> Capture {
        let start = 2 * RATE as usize + 321;
        let mut stream: Vec<f32> = white_noise(start + played.len() + 2 * RATE as usize, 7)
            .into_iter()
            .map(|v| v * 3e-4)
            .collect();
        for (d, s) in stream[start..].iter_mut().zip(played) {
            *d += s;
        }
        let mut events = Detector::new(length, RATE).push(&stream);
        match (events.pop(), events.len()) {
            (Some(DetectEvent::Captured(c)), 0) => c,
            other => panic!("not one capture: {other:?}"),
        }
    }

    /// The drift of `played` as measured, and whether it is taken for a dropout.
    fn verdict(played: &[f32], length: SweepLength) -> (f64, bool) {
        let c = capture(played, length);
        let raw = deconvolve(&c.recording, c.marker_a, c.drift_ratio, length, RATE).unwrap();
        let ir = long_ir(&raw, length.seconds());
        (c.drift_ppm, audio_dropped(&ir, c.drift_ppm))
    }

    /// The sample of the stimulus where the sweep reaches `hz`.
    fn sample_at(hz: f64, length: SweepLength) -> usize {
        let stim = sweep_stimulus(length, RATE);
        let part = (hz / crate::signal::SWEEP_F1).ln()
            / (crate::signal::SWEEP_F2 / crate::signal::SWEEP_F1).ln();
        stim.sweep_start + (part * stim.sweep_len as f64) as usize
    }

    fn without(x: &[f32], at: usize, count: usize) -> Vec<f32> {
        [&x[..at], &x[at + count..]].concat()
    }

    /// `x` played by a device whose speed goes evenly from `from` to `to` ppm above nominal
    /// between the markers.
    fn sped_up(x: &[f32], length: SweepLength, from: f64, to: f64) -> Vec<f32> {
        let a = sweep_stimulus(length, RATE).marker_a as f64;
        let span = expected_spacing(length) * f64::from(RATE);
        let mut position = 0.0;
        played_at(x, move |_| {
            let at = position;
            let t = ((at - a) / span).clamp(0.0, 1.0);
            position += 1.0 + (from + t * (to - from)) * 1e-6;
            at
        })
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn lost_audio_is_found_at_every_length() {
        for length in LENGTHS {
            let played = headphone(length);
            let middle = sample_at(450.0, length);
            for count in [256, 1024] {
                let (drift, dropped) = verdict(&without(&played, middle, count), length);
                assert!(drift < -MAX_CLOCK_DRIFT_PPM, "{length:?} {count}: {drift}");
                assert!(dropped, "{length:?}: {count} samples lost, {drift:.0} ppm");
            }
            let mut repeated = played[..middle].to_vec();
            repeated.extend_from_slice(&played[middle - 1024..]);
            let (drift, dropped) = verdict(&repeated, length);
            assert!(dropped, "{length:?}: 1024 repeated, {drift:.0} ppm");
        }
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn a_long_loss_is_found_outside_the_bands() {
        for length in LENGTHS {
            let played = headphone(length);
            let gap = sweep_stimulus(length, RATE).sweep_start - RATE as usize / 4;
            for at in [gap, sample_at(40.0, length)] {
                let (drift, dropped) = verdict(&without(&played, at, 1024), length);
                assert!(dropped, "{length:?}: lost at sample {at}, {drift:.0} ppm");
            }
        }
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn another_clock_is_no_dropout() {
        for length in LENGTHS {
            let played = headphone(length);
            // Two sound cards, then a Bluetooth headphone emptying its buffer.
            for ppm in [300.0, 2900.0] {
                let (drift, dropped) = verdict(&resample(&played, 1.0 + ppm * 1e-6), length);
                assert!((drift + ppm).abs() < 20.0, "{length:?} {ppm}: {drift}");
                assert!(!dropped, "{length:?}: a clock {ppm} ppm fast");
            }
        }
    }

    // A headphone keeps its Bluetooth buffer level by changing its speed little by little. A
    // real one went through about this much during a 6 s sweep.
    // Bugs caught: 0, False positives: 0
    #[test]
    fn a_gradual_speed_change_is_no_dropout() {
        for length in LENGTHS {
            let played = headphone(length);
            for (from, to) in [(1900.0, 3900.0), (3900.0, 1900.0)] {
                let (drift, dropped) = verdict(&sped_up(&played, length, from, to), length);
                assert!((-3000.0..-2800.0).contains(&drift), "{length:?}: {drift}");
                assert!(!dropped, "{length:?}: {from} to {to} ppm fast");
            }
        }
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn a_concealed_bluetooth_packet_is_no_dropout() {
        let length = SweepLength::Normal;
        let mut played = headphone(length);
        // 20 ms replaced by silence: the audio after it keeps its place.
        let at = sample_at(1000.0, length);
        played[at..at + 960].fill(0.0);
        let (drift, dropped) = verdict(&resample(&played, 1.0029), length);
        assert!(drift < -MAX_CLOCK_DRIFT_PPM, "{drift}");
        assert!(!dropped);
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn bands_lost_in_the_noise_keep_their_place() {
        // A gradual change over all 19 bands, 7.5 ms from end to end.
        let mut bands: Vec<_> = (0..19)
            .map(|i| Some(f64::from(i) * 0.0075 / 18.0))
            .collect();
        assert!(!jumps(&bands));
        bands[6..14].fill(None);
        assert!(!jumps(&bands), "nor across a gap");
        // A step with no clear band beside it.
        let mut bands: Vec<_> = (0..19)
            .map(|i| Some(if i < 9 { 0.0 } else { 0.005 }))
            .collect();
        (bands[7], bands[10]) = (None, None);
        assert!(jumps(&bands));
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn noise_and_tiny_responses_give_no_verdict() {
        let noise = ImpulseResponse {
            rate: RATE,
            samples: white_noise(RATE as usize, 3),
            peak: RATE as usize / 2,
        };
        assert!(!audio_dropped(&noise, -3000.0));
        // The last is a rate no device has, from a broken file: the FFT would be huge.
        for (rate, samples, peak) in [
            (RATE, vec![], 0),
            (RATE, vec![1.0], 0),
            (RATE, vec![0.0, 1.0, 0.5], 9),
            (u32::MAX, vec![0.0, 1.0, 0.5], 1),
        ] {
            let ir = ImpulseResponse {
                rate,
                samples,
                peak,
            };
            assert!(!audio_dropped(&ir, -3000.0));
        }
    }
}
