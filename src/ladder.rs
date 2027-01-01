// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (C) 2026 Orozco Sergio Sebastián — https://github.com/SSOROZCO/AURUM
// Parte de AURUM. Hecho en Mendoza, Argentina. Mate, los Andes y buen oído.
// src/ladder.rs
//! La escalera PCM: qué intentar y en qué orden. Función pura, no toca
//! ningún dispositivo. Un escalón que `Caps` no permite no se genera.
//!
//! Orden firmado: Exact, Resampled, Truncated, Shared.
//! En DSD: Native, Dop, y Shared con el PCM de CRIBA.
#![allow(dead_code)]

use crate::hal::{Attempt, Caps, DevicePath, Intent, Policy, Resampler, RungId, Target};
use crate::probe::{SampleFormat, pick_pcm_format};
use crate::verdict::{UNITY_TOLERANCE_DB, carrier_for_dop, carrier_for_native};

/// El mayor múltiplo que se busca: 32 x 48.000 = 1.536.000.
const MAX_MULTIPLE: u32 = 32;

/// Base de la familia de una tasa: 44.100 o 48.000.
fn family(rate: u32) -> Option<u32> {
    if rate == 0 {
        None
    } else if rate % 11_025 == 0 {
        Some(44_100)
    } else if rate % 8_000 == 0 {
        Some(48_000)
    } else {
        None
    }
}

/// El formato sin pérdida para `bits` entre los que llegan a `rate`.
fn lossless_at(caps: &Caps, rate: u32, bits: u32) -> Option<SampleFormat> {
    pick_pcm_format(&caps.formats_at(rate), bits)
}

/// Múltiplos de `base` a los que llega algún formato sin pérdida.
fn supported(caps: &Caps, base: u32, bits: u32) -> Vec<u32> {
    (1..=MAX_MULTIPLE)
        .map(|k| k * base)
        .filter(|&r| lossless_at(caps, r, bits).is_some())
        .collect()
}

/// `a` está más cerca de `f` que `b`, medido por razón (la mayor sobre la
/// menor). Multiplicación cruzada: sin flotantes.
fn ratio_order(a: u32, b: u32, f: u32) -> std::cmp::Ordering {
    let ratio = |r: u32| (u64::from(r.max(f)), u64::from(r.min(f)));
    let ((hi_a, lo_a), (hi_b, lo_b)) = (ratio(a), ratio(b));
    (hi_a * lo_b).cmp(&(hi_b * lo_a))
}

/// Tasa para remuestrear: la más cercana por razón dentro de la familia del
/// archivo, distinta de la del archivo. Solo cruza de familia si la suya no
/// tiene ninguna. En empate gana la más alta.
fn resample_rate(caps: &Caps, file_rate: u32, bits: u32) -> Option<u32> {
    let mut pool = family(file_rate).map_or_else(Vec::new, |base| supported(caps, base, bits));
    if pool.is_empty() {
        pool = supported(caps, 44_100, bits);
        pool.extend(supported(caps, 48_000, bits));
    }
    pool.into_iter()
        .filter(|&r| r != file_rate)
        .min_by(|&a, &b| ratio_order(a, b, file_rate).then(b.cmp(&a)))
}

/// El formato más ancho que igual pierde bits.
fn truncating_format(available: &[SampleFormat], bits: u32) -> Option<SampleFormat> {
    [
        SampleFormat::S32Le,
        SampleFormat::S32Be,
        SampleFormat::S24Le,
        SampleFormat::S24_3Le,
        SampleFormat::S16Le,
    ]
    .into_iter()
    .find(|f| f.bits().is_some_and(|b| b < bits) && available.contains(f))
}

/// El formato propio del archivo, para entregárselo al servidor.
fn file_format(bits: u32) -> SampleFormat {
    match bits {
        0..=16 => SampleFormat::S16Le,
        17..=24 => SampleFormat::S24_3Le,
        _ => SampleFormat::S32Le,
    }
}

/// Nativo y DoP no pueden tocar un bit: con volumen o DSP no se ofrecen.
fn untouched(policy: &Policy) -> bool {
    let dsp = &policy.dsp;
    dsp.volume_db.abs() <= UNITY_TOLERANCE_DB
        && !dsp.replay_gain
        && !dsp.crossfade
        && dsp.eq_bands == 0
}

/// Tasa de portadora si DoP es posible en este DAC para este archivo.
fn dop_carrier(dsd_rate: u32, caps: &Caps) -> Option<u32> {
    carrier_for_dop(dsd_rate).filter(|&rate| caps.supports(SampleFormat::S32Le, rate))
}

/// DoP se habría intentado, pero nadie confirmó que en este DAC sea música.
pub fn dop_unconfirmed(intent: &Intent, caps: &Caps, policy: &Policy) -> bool {
    let Some(dsd_rate) = intent.dsd_rate else {
        return false;
    };
    policy.exclusive
        && untouched(policy)
        && intent.channels > 0
        && intent.channels <= caps.max_channels
        && dop_carrier(dsd_rate, caps).is_some()
        && !caps.dop.confirmed.contains(&dsd_rate)
        && !caps.dop.rejected.contains(&dsd_rate)
}

pub fn ladder(intent: &Intent, caps: &Caps, policy: &Policy, device: &DevicePath) -> Vec<Attempt> {
    let bits = intent.depth.bits();
    let exclusive = |rung, rate, format, resampler| Attempt {
        rung,
        target: Target::Exclusive(device.clone()),
        rate,
        format,
        channels: intent.channels,
        resampler,
        dsp: policy.dsp.clone(),
    };

    // DSD: con opt-in, nativo y después DoP. Siempre queda el servidor con el
    // PCM de CRIBA en 32 bits: nunca una escalera vacía.
    let dsd = intent.dsd_rate.is_some();

    let mut out = Vec::new();
    if let Some(dsd_rate) = intent.dsd_rate
        && policy.exclusive
        && untouched(policy)
        && intent.channels > 0
        && intent.channels <= caps.max_channels
    {
        if let Some(rate) = carrier_for_native(dsd_rate, 32)
            && caps.native_rates.contains(&rate)
            && !caps.degraded_dsd_rates.contains(&dsd_rate)
        {
            out.push(exclusive(
                RungId::Native,
                rate,
                SampleFormat::DsdU32Be,
                None,
            ));
        }
        // DoP está implementado pero no se ofrece, a propósito: nada en AURUM
        // guarda la confirmación, así que este escalón no se alcanza.
        // DoP solo con la confirmación guardada: sin ella puede ser ruido.
        if let Some(rate) = dop_carrier(dsd_rate, caps)
            && caps.dop.confirmed.contains(&dsd_rate)
        {
            out.push(exclusive(RungId::Dop, rate, SampleFormat::S32Le, None));
        }
    }
    if policy.exclusive && !dsd && intent.channels > 0 && intent.channels <= caps.max_channels {
        // El formato se elige entre los que llegan a la tasa de cada escalón.
        let at_file = caps.formats_at(intent.file_rate);
        if let Some(format) = pick_pcm_format(&at_file, bits) {
            out.push(exclusive(RungId::Exact, intent.file_rate, format, None));
        }
        // Se remuestrea solo si ningún formato sin pérdida llega a la tasa del
        // archivo: antes que truncar, remuestrear.
        if pick_pcm_format(&at_file, bits).is_none() {
            if let Some(rate) = resample_rate(caps, intent.file_rate, bits) {
                if let Some(format) = lossless_at(caps, rate, bits) {
                    out.push(exclusive(
                        RungId::Resampled,
                        rate,
                        format,
                        Some(Resampler::Brugv),
                    ));
                }
            }
        }
        if let Some(format) = truncating_format(&at_file, bits) {
            out.push(exclusive(RungId::Truncated, intent.file_rate, format, None));
        }
    }
    out.push(Attempt {
        rung: RungId::Shared,
        target: Target::Server,
        rate: intent.file_rate,
        format: if dsd {
            SampleFormat::S32Le
        } else {
            file_format(bits)
        },
        channels: intent.channels,
        resampler: None,
        dsp: policy.dsp.clone(),
    });
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hal::DopRates;
    use crate::hal::{FakeCaps, FormatRates, RateSet};
    use crate::probe::CANONICAL_RATES;
    use crate::verdict::SourceDepth;
    use RungId::*;
    use SampleFormat::*;

    fn intent(file_rate: u32, bits: u32) -> Intent {
        Intent {
            channels: 2,
            file_rate,
            dsd_rate: None,
            depth: SourceDepth::Integer(bits),
            lossy: false,
            narrowed: false,
        }
    }

    fn caps(formats: &[SampleFormat], rates: &[u32]) -> Caps {
        Caps {
            formats: Caps::uniform(formats, &RateSet::discrete(rates)),
            ..FakeCaps::q1(true)
        }
    }

    fn opted() -> Policy {
        Policy {
            exclusive: true,
            ..Policy::default()
        }
    }

    fn steps(intent: &Intent, caps: &Caps) -> Vec<(RungId, u32, SampleFormat)> {
        let device = DevicePath("hw:CARD=Q1,DEV=0".into());
        ladder(intent, caps, &opted(), &device)
            .iter()
            .map(|a| (a.rung, a.rate, a.format))
            .collect()
    }

    fn resampled(intent: &Intent, caps: &Caps) -> Option<u32> {
        steps(intent, caps)
            .iter()
            .find(|s| s.0 == Resampled)
            .map(|s| s.1)
    }

    #[test]
    fn q1_ladder_in_signed_order() {
        let q1 = FakeCaps::q1(true);
        assert_eq!(
            steps(&intent(44_100, 24), &q1),
            [(Exact, 44_100, S32Le), (Shared, 44_100, S24_3Le)]
        );
        assert_eq!(
            steps(&intent(705_600, 24), &q1),
            [(Resampled, 352_800, S32Le), (Shared, 705_600, S24_3Le)]
        );
    }

    #[test]
    fn family_goes_before_proximity() {
        let q1 = FakeCaps::q1(true);
        assert_eq!(resampled(&intent(705_600, 24), &q1), Some(352_800));
        assert_eq!(resampled(&intent(768_000, 24), &q1), Some(384_000));
        let c = caps(&[S32Le], &[48_000, 88_200]);
        assert_eq!(resampled(&intent(44_100, 16), &c), Some(88_200));
        // Por razón, no por Hz: 48k y 192k empatan y gana la de arriba.
        let c = caps(&[S32Le], &[48_000, 192_000]);
        assert_eq!(resampled(&intent(96_000, 16), &c), Some(192_000));
        // 176,4k está a razón 2 de 88,2k; 44,1k también, pero queda abajo.
        let c = caps(&[S32Le], &[44_100, 176_400]);
        assert_eq!(resampled(&intent(88_200, 16), &c), Some(176_400));
        // Empate en Hz; por razón, 192k está más cerca de 144k que 96k.
        let c = caps(&[S32Le], &[96_000, 192_000]);
        assert_eq!(resampled(&intent(144_000, 16), &c), Some(192_000));
    }

    #[test]
    fn crosses_family_only_without_its_own() {
        let only_48 = caps(&[S32Le], &[48_000, 96_000]);
        assert_eq!(resampled(&intent(44_100, 16), &only_48), Some(48_000));
        // La única de su familia es la del archivo: repetiría Exact.
        let both = caps(&[S32Le], &[44_100, 48_000]);
        assert_eq!(resampled(&intent(44_100, 16), &both), None);
    }

    #[test]
    fn truncated_takes_the_widest_below_the_source() {
        let c = caps(&[S16Le, S24_3Le, S24Le], &[96_000]);
        assert_eq!(
            steps(&intent(96_000, 32), &c)[0],
            (Truncated, 96_000, S24Le)
        );
        let c = caps(&[S16Le], &[96_000]);
        assert_eq!(
            steps(&intent(96_000, 24), &c),
            [(Truncated, 96_000, S16Le), (Shared, 96_000, S24_3Le)]
        );
    }

    /// Tasas canónicas hasta `max`.
    fn upto(format: SampleFormat, max: u32) -> FormatRates {
        let rates: Vec<u32> = CANONICAL_RATES
            .iter()
            .copied()
            .filter(|&r| r <= max)
            .collect();
        FormatRates {
            format,
            rates: RateSet::discrete(&rates),
        }
    }

    #[test]
    fn the_format_has_to_reach_the_rate() {
        let mut c = caps(&[], &[]);
        c.formats = vec![upto(S24_3Le, 96_000), upto(S32Le, 384_000)];
        assert_eq!(
            steps(&intent(192_000, 24), &c),
            [(Exact, 192_000, S32Le), (Shared, 192_000, S24_3Le)]
        );
        assert_eq!(steps(&intent(96_000, 24), &c)[0], (Exact, 96_000, S24_3Le));
        // Con S16 hasta arriba, truncar queda detrás del escalón sin pérdida.
        c.formats.push(upto(S16Le, 384_000));
        assert_eq!(
            steps(&intent(192_000, 24), &c),
            [
                (Exact, 192_000, S32Le),
                (Truncated, 192_000, S16Le),
                (Shared, 192_000, S24_3Le)
            ]
        );
    }

    #[test]
    fn resampling_goes_before_truncating() {
        let mut c = caps(&[], &[]);
        c.formats = vec![upto(S16Le, 192_000), upto(S32Le, 96_000)];
        assert_eq!(
            steps(&intent(192_000, 24), &c),
            [
                (Resampled, 96_000, S32Le),
                (Truncated, 192_000, S16Le),
                (Shared, 192_000, S24_3Le)
            ]
        );
    }

    #[test]
    fn resampling_only_looks_at_rates_that_keep_the_bits() {
        let mut c = caps(&[], &[]);
        c.formats = vec![upto(S16Le, 88_200), upto(S32Le, 48_000)];
        assert_eq!(resampled(&intent(176_400, 24), &c), Some(44_100));
        assert_eq!(resampled(&intent(176_400, 16), &c), Some(88_200));
    }

    #[test]
    fn impossible_rungs_are_absent() {
        let mut six = intent(44_100, 16);
        six.channels = 6;
        assert_eq!(steps(&six, &FakeCaps::q1(true)), [(Shared, 44_100, S16Le)]);
        // Tasa que el DAC no tiene: no hay Exact.
        let c = caps(&[S32Le], &[48_000]);
        assert_eq!(
            steps(&intent(96_000, 16), &c),
            [(Resampled, 48_000, S32Le), (Shared, 96_000, S16Le)]
        );
    }

    #[test]
    fn shared_goes_to_the_server_and_the_rest_to_the_device() {
        let device = DevicePath("hw:CARD=Q1,DEV=0".into());
        let all = ladder(&intent(44_100, 16), &FakeCaps::q1(true), &opted(), &device);
        for a in all {
            match a.rung {
                Shared => assert_eq!(a.target, Target::Server),
                _ => assert_eq!(a.target, Target::Exclusive(device.clone())),
            }
        }
    }

    #[test]
    fn without_opt_in_there_is_only_shared() {
        let device = DevicePath("hw:CARD=Q1,DEV=0".into());
        // Casos que con opt-in darían Exact, Resampled y Truncated.
        let cases = [
            (intent(44_100, 24), FakeCaps::q1(true)),
            (intent(705_600, 24), FakeCaps::q1(true)),
            (intent(96_000, 24), caps(&[S16Le], &[96_000])),
        ];
        for (i, c) in cases {
            let all = ladder(&i, &c, &Policy::default(), &device);
            assert_eq!(all.len(), 1);
            assert_eq!((all[0].rung, &all[0].target), (Shared, &Target::Server));
        }
    }

    #[test]
    fn opt_in_enables_the_exclusive_rungs() {
        let rungs: Vec<_> = steps(&intent(96_000, 32), &caps(&[S32Le, S16Le], &[96_000]))
            .iter()
            .map(|s| s.0)
            .collect();
        assert_eq!(rungs, [Exact, Truncated, Shared]);
    }

    fn dsd(dsd_rate: u32) -> Intent {
        let mut i = intent(88_200, 32);
        i.dsd_rate = Some(dsd_rate);
        i
    }

    /// Lo medido en el Q1 Mark II.
    fn dsd_caps() -> Caps {
        Caps {
            native_dsd: true,
            native_rates: vec![88_200, 176_400, 352_800],
            dop: DopRates {
                confirmed: vec![2_822_400, 5_644_800],
                rejected: Vec::new(),
            },
            degraded_dsd_rates: Vec::new(),
            ..FakeCaps::q1(true)
        }
    }

    #[test]
    fn dsd_tries_native_then_dop_then_criba() {
        assert_eq!(
            steps(&dsd(2_822_400), &dsd_caps()),
            [
                (Native, 88_200, DsdU32Be),
                (Dop, 176_400, S32Le),
                (Shared, 88_200, S32Le)
            ]
        );
        // DSD256 pediría 705,6 kHz de portadora DoP.
        assert_eq!(
            steps(&dsd(11_289_600), &dsd_caps()),
            [(Native, 352_800, DsdU32Be), (Shared, 88_200, S32Le)]
        );
    }

    #[test]
    fn a_degraded_or_absent_dsd_rate_is_not_offered() {
        let mut c = dsd_caps();
        c.degraded_dsd_rates = vec![2_822_400];
        assert_eq!(steps(&dsd(2_822_400), &c)[0].0, Dop);
        c.dop = DopRates {
            confirmed: Vec::new(),
            rejected: vec![2_822_400],
        };
        assert_eq!(steps(&dsd(2_822_400), &c), [(Shared, 88_200, S32Le)]);
        let mut c = dsd_caps();
        c.native_rates.clear();
        c.dop = DopRates::default();
        assert_eq!(steps(&dsd(2_822_400), &c), [(Shared, 88_200, S32Le)]);
    }

    #[test]
    fn dsd_bits_are_not_offered_without_opt_in_or_at_lower_volume() {
        let device = DevicePath("hw:CARD=Q1,DEV=0".into());
        let mut quiet = opted();
        quiet.dsp.volume_db = -6.0;
        for policy in [Policy::default(), quiet] {
            let all = ladder(&dsd(2_822_400), &dsd_caps(), &policy, &device);
            assert_eq!(all.len(), 1);
            assert_eq!(all[0].rung, Shared);
        }
    }

    #[test]
    fn dsd_source_falls_to_shared() {
        let mut dsd = intent(176_400, 1);
        dsd.dsd_rate = Some(2_822_400);
        let caps = Caps {
            native_rates: Vec::new(),
            ..FakeCaps::q1(true)
        };
        assert_eq!(steps(&dsd, &caps), [(Shared, 176_400, S32Le)]);
    }

    #[test]
    fn dop_is_offered_only_when_confirmed() {
        let no_native = |dop| Caps {
            native_rates: Vec::new(),
            dop,
            ..dsd_caps()
        };
        let rate = 2_822_400;
        let criba = [(Shared, 88_200, S32Le)];
        assert_eq!(steps(&dsd(rate), &no_native(DopRates::default())), criba);
        let rejected = DopRates {
            confirmed: Vec::new(),
            rejected: vec![rate],
        };
        assert_eq!(steps(&dsd(rate), &no_native(rejected)), criba);
        // La confirmación es por tasa: la de DSD128 no vale para DSD64.
        let other = DopRates {
            confirmed: vec![5_644_800],
            rejected: Vec::new(),
        };
        assert_eq!(steps(&dsd(rate), &no_native(other)), criba);
        let clean = DopRates {
            confirmed: vec![rate],
            rejected: Vec::new(),
        };
        assert_eq!(
            steps(&dsd(rate), &no_native(clean))[0],
            (Dop, 176_400, S32Le)
        );
    }

    #[test]
    fn dop_is_flagged_as_unconfirmed_only_when_it_would_have_been_tried() {
        let caps = Caps {
            dop: DopRates::default(),
            ..dsd_caps()
        };
        let mut quiet = opted();
        quiet.dsp.volume_db = -6.0;
        assert!(dop_unconfirmed(&dsd(2_822_400), &caps, &opted()));
        assert!(!dop_unconfirmed(&dsd(2_822_400), &caps, &Policy::default()));
        assert!(!dop_unconfirmed(&dsd(2_822_400), &caps, &quiet));
        // DSD256 no tiene portadora DoP en este DAC.
        assert!(!dop_unconfirmed(&dsd(11_289_600), &caps, &opted()));
        assert!(!dop_unconfirmed(&dsd(2_822_400), &dsd_caps(), &opted()));
        assert!(!dop_unconfirmed(&intent(44_100, 16), &caps, &opted()));
    }

    #[test]
    fn q1_offers_native_dsd_from_64_to_256() {
        let q1 = FakeCaps::q1(true);
        for (dsd_rate, carrier) in [
            (2_822_400, 88_200),
            (5_644_800, 176_400),
            (11_289_600, 352_800),
        ] {
            assert_eq!(steps(&dsd(dsd_rate), &q1)[0], (Native, carrier, DsdU32Be));
        }
    }
}
