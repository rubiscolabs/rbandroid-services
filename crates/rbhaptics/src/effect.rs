//! `VibrationEffect` as plain data, and the plan a linear motor can play.
//!
//! The wire parsing (parcels) is in `rbserver::vibface`; this module only has the model, so it can be tested without binder.
//! Segment semantics are those of `android.os.vibrator.*Segment` (Android 16 QPR2, `frameworks/base/core/java/android/os/vibrator`).

/// `VibrationEffect.EFFECT_*` ids (prebaked effects).
pub mod effect_id {
    pub const CLICK: i32 = 0;
    pub const DOUBLE_CLICK: i32 = 1;
    pub const TICK: i32 = 2;
    pub const THUD: i32 = 3;
    pub const POP: i32 = 4;
    pub const HEAVY_CLICK: i32 = 5;
    pub const RINGTONE_1: i32 = 6;
    pub const RINGTONE_15: i32 = 20;
    pub const TEXTURE_TICK: i32 = 21;
}

/// `VibrationEffect.Composition.PRIMITIVE_*`.
pub mod primitive {
    pub const NOOP: i32 = 0;
    pub const CLICK: i32 = 1;
    pub const THUD: i32 = 2;
    pub const SPIN: i32 = 3;
    pub const QUICK_RISE: i32 = 4;
    pub const SLOW_RISE: i32 = 5;
    pub const QUICK_FALL: i32 = 6;
    pub const TICK: i32 = 7;
    pub const LOW_TICK: i32 = 8;
}

#[derive(Debug, Clone, PartialEq)]
pub enum Segment {
    /// `StepSegment`: constant amplitude (0..1, -1 = the device default) for a duration
    Step { amplitude: f32, frequency_hz: f32, duration_ms: i64 },
    /// `RampSegment`
    Ramp { start_amplitude: f32, end_amplitude: f32, start_frequency_hz: f32, end_frequency_hz: f32, duration_ms: i64 },
    /// `PrebakedSegment`: `strength` 0 light, 1 medium, 2 strong
    Prebaked { effect_id: i32, fallback: bool, strength: i32 },
    /// `PrimitiveSegment`: `delay_ms` is the pause BEFORE the primitive
    Primitive { id: i32, scale: f32, delay_ms: i64, delay_type: i32 },
    /// PWLE (envelope) segments are accepted and played as their average amplitude
    Pwle { start_amplitude: f32, end_amplitude: f32, duration_ms: i64 },
}

#[derive(Debug, Clone, PartialEq)]
pub enum Effect {
    /// `VibrationEffect.Composed`: segments and the index to repeat from (-1: no repeat)
    Composed { segments: Vec<Segment>, repeat_index: i32 },
    /// `VibrationEffect.VendorEffect`: vendor data this HAL does not know
    Vendor,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Combined {
    Mono(Effect),
    Stereo(Vec<(i32, Effect)>),
    Sequential(Vec<(i64, Combined)>),
}

/// One thing the motor does: `amplitude` 0 is a pause.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Step {
    pub duration_ms: u32,
    pub amplitude: f32,
}

/// What to play: the steps, and the index of the step a repeating plan restarts from (steps before it play once).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Plan {
    pub steps: Vec<Step>,
    pub repeat_from: Option<usize>,
}

impl Plan {
    pub fn total_ms(&self) -> u64 {
        self.steps.iter().map(|s| s.duration_ms as u64).sum()
    }
}

/// The prebaked effects as motor steps (a linear actuator has no waveform library; these are what a click feels like on one):
/// a short strong pulse for a click, two for a double click, a weaker shorter one for a tick, a long soft one for a thud...
pub fn prebaked(effect_id: i32, strength: i32) -> Vec<Step> {
    use effect_id::*;
    // strength: light 0.6x, medium 1x, strong 1x (already near full)
    let k = match strength {
        0 => 0.6,
        _ => 1.0,
    };
    let p = |ms: u32, a: f32| Step { duration_ms: ms, amplitude: (a * k).min(1.0) };
    let gap = |ms: u32| Step { duration_ms: ms, amplitude: 0.0 };
    match effect_id {
        CLICK => vec![p(16, 0.75)],
        DOUBLE_CLICK => vec![p(16, 0.75), gap(100), p(16, 1.0)],
        TICK => vec![p(8, 0.4)],
        THUD => vec![p(40, 0.6)],
        POP => vec![p(12, 0.55)],
        HEAVY_CLICK => vec![p(32, 1.0)],
        TEXTURE_TICK => vec![p(6, 0.25)],
        RINGTONE_1..=RINGTONE_15 => vec![p(300, 1.0), gap(200), p(300, 1.0), gap(1000)],
        _ => vec![],
    }
}

fn primitive_steps(id: i32, scale: f32) -> Vec<Step> {
    use primitive::*;
    let s = scale.clamp(0.0, 1.0);
    let p = |ms: u32, a: f32| Step { duration_ms: ms, amplitude: (a * s).clamp(0.0, 1.0) };
    match id {
        CLICK => vec![p(16, 0.8)],
        THUD => vec![p(40, 0.7)],
        SPIN => vec![p(60, 0.5), p(60, 0.7), p(60, 0.5)],
        QUICK_RISE => vec![p(10, 0.3), p(10, 0.6), p(10, 1.0)],
        SLOW_RISE => (1..=10).map(|i| p(15, i as f32 / 10.0)).collect(),
        QUICK_FALL => vec![p(10, 1.0), p(10, 0.6), p(10, 0.3)],
        TICK => vec![p(8, 0.45)],
        LOW_TICK => vec![p(10, 0.3)],
        _ => vec![],
    }
}

const RAMP_STEP_MS: i64 = 10;

fn clamp_ms(ms: i64) -> u32 {
    ms.clamp(0, u32::MAX as i64) as u32
}

fn amp(a: f32) -> f32 {
    // VibrationEffect.DEFAULT_AMPLITUDE (-1) = the hardware default = full strength for a motor with a single level
    if a < 0.0 {
        1.0
    } else {
        a.clamp(0.0, 1.0)
    }
}

/// Segments to motor steps. `Vendor` effects have no plan (the caller refuses them).
pub fn plan(effect: &Effect) -> Option<Plan> {
    let Effect::Composed { segments, repeat_index } = effect else { return None };
    let mut steps: Vec<Step> = vec![];
    let mut repeat_from = None;
    for (i, seg) in segments.iter().enumerate() {
        if *repeat_index >= 0 && i == *repeat_index as usize {
            repeat_from = Some(steps.len());
        }
        let before = steps.len();
        match seg {
            Segment::Step { amplitude, duration_ms, .. } => steps.push(Step { duration_ms: clamp_ms(*duration_ms), amplitude: amp(*amplitude) }),
            Segment::Ramp { start_amplitude, end_amplitude, duration_ms, .. } => {
                let (a0, a1) = (amp(*start_amplitude), amp(*end_amplitude));
                let n = ((*duration_ms + RAMP_STEP_MS - 1) / RAMP_STEP_MS).max(1);
                for k in 0..n {
                    let t = if n > 1 { k as f32 / (n - 1) as f32 } else { 0.0 };
                    let d = (*duration_ms - k * RAMP_STEP_MS).min(RAMP_STEP_MS);
                    steps.push(Step { duration_ms: clamp_ms(d), amplitude: a0 + (a1 - a0) * t });
                }
            }
            Segment::Prebaked { effect_id, strength, .. } => steps.extend(prebaked(*effect_id, *strength)),
            Segment::Primitive { id, scale, delay_ms, .. } => {
                if *delay_ms > 0 {
                    steps.push(Step { duration_ms: clamp_ms(*delay_ms), amplitude: 0.0 });
                }
                steps.extend(primitive_steps(*id, *scale));
            }
            Segment::Pwle { start_amplitude, end_amplitude, duration_ms } => steps.push(Step { duration_ms: clamp_ms(*duration_ms), amplitude: (amp(*start_amplitude) + amp(*end_amplitude)) / 2.0 }),
        }
        // empty steps go as they come, so the repeat index keeps pointing at the right place
        let mut k = before;
        while k < steps.len() {
            if steps[k].duration_ms == 0 {
                steps.remove(k);
            } else {
                k += 1;
            }
        }
    }
    Some(Plan { steps, repeat_from: if *repeat_index >= 0 { repeat_from.or(Some(0)) } else { None } })
}

/// The waveform of `VibrationEffect.createWaveform(long[] timings, int[] amplitudes, int repeat)` as an effect: the timings alternate
/// off / on starting with OFF; amplitudes are 0..255 per timing (0 = off) or `DEFAULT_AMPLITUDE`.
pub fn waveform(timings: &[i64], amplitudes: Option<&[i32]>, repeat: i32) -> Effect {
    let segs = timings
        .iter()
        .enumerate()
        .map(|(i, t)| {
            let a = match amplitudes {
                Some(a) => a.get(i).map(|v| if *v < 0 { -1.0 } else { *v as f32 / 255.0 }).unwrap_or(0.0),
                None => {
                    if i % 2 == 1 {
                        -1.0
                    } else {
                        0.0
                    }
                }
            };
            Segment::Step { amplitude: a, frequency_hz: 0.0, duration_ms: *t }
        })
        .collect();
    Effect::Composed { segments: segs, repeat_index: repeat }
}

/// `HapticFeedbackConstants` -> the prebaked effect a touch / key / gesture uses (`HapticFeedbackVibrationProvider`), as primitive-free
/// motor steps. `None` = no feedback for that constant.
pub fn haptic_constant(constant: i32) -> Option<Vec<Step>> {
    use effect_id::*;
    // 0 LONG_PRESS, 1 VIRTUAL_KEY, 3 KEYBOARD_TAP, 4 CLOCK_TICK, 5 CALENDAR_DATE, 6 CONTEXT_CLICK, 7 KEYBOARD_RELEASE, 8 VIRTUAL_KEY_RELEASE,
    // 9 TEXT_HANDLE_MOVE, 10 ENTRY_BUMP, 11 DRAG_CROSSING, 12 GESTURE_START, 13 GESTURE_END, 16 CONFIRM, 17 REJECT, 18 SAFE_MODE_ENABLED,
    // 19 ASSISTANT_BUTTON, 20 LONG_PRESS_POWER_BUTTON, 21 TOGGLE_ON, 22 TOGGLE_OFF, 23 GESTURE_THRESHOLD_ACTIVATE,
    // 24 GESTURE_THRESHOLD_DEACTIVATE, 25 DRAG_START, 26 SEGMENT_TICK, 27 SEGMENT_FREQUENT_TICK, 28 NO_HAPTICS (-1 is also none)
    let id = match constant {
        0 | 20 | 25 => HEAVY_CLICK,
        1 | 3 | 8 | 7 | 18 | 19 | 21 | 23 => CLICK,
        4 | 5 | 9 | 26 | 27 | 22 | 24 | 10 | 11 => TICK,
        6 | 12 | 13 | 16 => CLICK,
        17 => DOUBLE_CLICK,
        _ => return None,
    };
    Some(prebaked(id, 1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_shot_is_a_single_step_and_waveform_alternates_off_on() {
        let e = Effect::Composed { segments: vec![Segment::Step { amplitude: -1.0, frequency_hz: 0.0, duration_ms: 500 }], repeat_index: -1 };
        let p = plan(&e).unwrap();
        assert_eq!(p.steps, vec![Step { duration_ms: 500, amplitude: 1.0 }]);
        assert_eq!(p.repeat_from, None);
        // createWaveform(new long[]{0, 100, 50, 200}, new int[]{0, 255, 0, 128}, 0)
        let w = waveform(&[0, 100, 50, 200], Some(&[0, 255, 0, 128]), 0);
        let p = plan(&w).unwrap();
        assert_eq!(p.steps.len(), 3, "the zero-length leading off step is dropped");
        assert_eq!(p.steps[0], Step { duration_ms: 100, amplitude: 1.0 });
        assert_eq!(p.steps[1].amplitude, 0.0);
        assert!((p.steps[2].amplitude - 128.0 / 255.0).abs() < 1e-6);
        assert_eq!(p.repeat_from, Some(0));
        assert_eq!(p.total_ms(), 350);
        // timings only: odd entries are on at the default amplitude
        let p = plan(&waveform(&[10, 20, 30], None, -1)).unwrap();
        assert_eq!(p.steps, vec![Step { duration_ms: 10, amplitude: 0.0 }, Step { duration_ms: 20, amplitude: 1.0 }, Step { duration_ms: 30, amplitude: 0.0 }]);
    }

    #[test]
    fn repeat_index_points_into_the_plan_after_dropped_steps() {
        let e = Effect::Composed {
            segments: vec![
                Segment::Step { amplitude: 0.0, frequency_hz: 0.0, duration_ms: 0 },
                Segment::Step { amplitude: 1.0, frequency_hz: 0.0, duration_ms: 100 },
                Segment::Step { amplitude: 0.0, frequency_hz: 0.0, duration_ms: 100 },
                Segment::Step { amplitude: 0.5, frequency_hz: 0.0, duration_ms: 100 },
            ],
            repeat_index: 2,
        };
        let p = plan(&e).unwrap();
        assert_eq!(p.steps.len(), 3);
        assert_eq!(p.repeat_from, Some(1), "segment 2 is step 1 once the empty first segment is gone");
    }

    #[test]
    fn ramps_are_discretised_and_primitives_scale_and_delay() {
        let r = plan(&Effect::Composed { segments: vec![Segment::Ramp { start_amplitude: 0.0, end_amplitude: 1.0, start_frequency_hz: 0.0, end_frequency_hz: 0.0, duration_ms: 100 }], repeat_index: -1 }).unwrap();
        assert_eq!(r.steps.len(), 10);
        assert!(r.steps.first().unwrap().amplitude < 0.01 && (r.steps.last().unwrap().amplitude - 1.0).abs() < 1e-6);
        assert_eq!(r.total_ms(), 100);
        let c = plan(&Effect::Composed {
            segments: vec![
                Segment::Primitive { id: primitive::CLICK, scale: 1.0, delay_ms: 0, delay_type: 0 },
                Segment::Primitive { id: primitive::TICK, scale: 0.5, delay_ms: 100, delay_type: 0 },
            ],
            repeat_index: -1,
        })
        .unwrap();
        assert_eq!(c.steps.len(), 3);
        assert_eq!(c.steps[1], Step { duration_ms: 100, amplitude: 0.0 });
        assert!(c.steps[2].amplitude < c.steps[0].amplitude);
    }

    #[test]
    fn prebaked_effects_and_haptic_constants() {
        assert_eq!(prebaked(effect_id::CLICK, 1).len(), 1);
        assert_eq!(prebaked(effect_id::DOUBLE_CLICK, 1).len(), 3);
        assert!(prebaked(effect_id::CLICK, 0)[0].amplitude < prebaked(effect_id::CLICK, 2)[0].amplitude, "light < strong");
        assert!(prebaked(99, 1).is_empty());
        assert_eq!(haptic_constant(0).unwrap(), prebaked(effect_id::HEAVY_CLICK, 1), "long press");
        assert_eq!(haptic_constant(17).unwrap().len(), 3, "reject is a double click");
        assert!(haptic_constant(-1).is_none() && haptic_constant(28).is_none());
        assert!(plan(&Effect::Vendor).is_none());
    }
}
