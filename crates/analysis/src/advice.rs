//! "What would help": per-verdict advice, the defensible FPS range, and the channel advisor.

use latency::classify::expected_dram_ns;
use model::{Advice, CurvePoint, DimmInfo, GameVerdict};

/// RAM-speed share at/above which channel advice is shown for a CPU-limited game.
pub const ADVICE_RAM_SHARE_MIN: f32 = 0.15;
/// Fraction of the upper-bound stall time assumed for the pessimistic end of the FPS range.
pub const FPS_RANGE_LOW_FACTOR: f64 = 0.5;
/// Minimum predicted FPS gain (fraction) before a range is shown at all.
pub const FPS_RANGE_MIN_GAIN: f64 = 0.10;

pub struct AdviceCtx<'a> {
    pub verdict: GameVerdict,
    /// Upper end of the critical thread's RAM-wait share.
    pub ram_share: Option<f32>,
    /// Lower end of the critical thread's RAM-wait share (None: assume half of the upper end).
    pub ram_low: Option<f32>,
    pub frame_ms: f32,
    pub main_busy: f32,
    pub gpu_util: f32,
    pub fps_avg: f32,
    pub cap_fps: Option<f32>,
    pub total_bps: Option<f64>,
    pub measured_bps: Option<f64>,
    pub curve: Option<&'a [CurvePoint]>,
    pub events_lost: u64,
    pub dimms: &'a [DimmInfo],
    /// Name of another app that caused stutters, if known.
    pub stutter_app: Option<&'a str>,
}

pub fn advice_for(c: &AdviceCtx) -> Vec<Advice> {
    let plain = |t: &str| Advice {
        text: t.to_string(),
        fps_range: None,
    };
    let mut v = Vec::new();
    match c.verdict {
        GameVerdict::Capped => v.push(plain(
            "Raise the game's FPS cap or turn up quality settings: your PC has headroom. Faster RAM won't raise FPS while the game is capped.",
        )),
        GameVerdict::Gpu => v.push(plain(
            "Lower the resolution, render scale or shadows. Upgrading RAM speed or RAM space won't raise FPS here.",
        )),
        GameVerdict::CpuMainThread => {
            v.push(plain(
                "Lower view distance and object-heavy settings; a CPU with faster speed per core helps most. A graphics card upgrade won't help.",
            ));
            ram_advice(c, &mut v);
        }
        GameVerdict::CpuChain => {
            v.push(plain(
                "A CPU with faster cores helps most; a better graphics card won't. Lower physics/crowd/view-distance settings.",
            ));
            ram_advice(c, &mut v);
        }
        GameVerdict::EngineLimited => v.push(plain(
            "Check the in-game FPS limit and physics settings; upgrades may not help because the game waits on itself.",
        )),
        GameVerdict::CpuWaitingRam => {
            v.push(plain(
                "Fill empty memory channels (see below) and close apps that use a lot of RAM speed. A graphics card upgrade won't help.",
            ));
            ram_advice(c, &mut v);
        }
        GameVerdict::CpuAllCores => {
            v.push(plain("Close background apps; a CPU with more cores would help."));
        }
        GameVerdict::RamSpace => {
            v.push(plain("Close other apps or add RAM space (capacity): Windows is swapping to disk."));
        }
        GameVerdict::Vram => v.push(plain("Lower texture quality: graphics memory is full.")),
        GameVerdict::Stutters => match c.stutter_app {
            Some(app) => v.push(Advice {
                text: format!("Install the game on an SSD and close {app}, which caused stutters."),
                fps_range: None,
            }),
            None => v.push(plain("Install the game on an SSD and close background apps.")),
        },
        GameVerdict::NotSure => v.push(plain("Record for longer in a busy scene to get a clear answer.")),
    }
    v
}

fn ram_advice(c: &AdviceCtx, v: &mut Vec<Advice>) {
    let waiting = c.verdict == GameVerdict::CpuWaitingRam;
    if !waiting && !c.ram_share.is_some_and(|s| s >= ADVICE_RAM_SHARE_MIN) {
        return;
    }
    let Some(a) = channel_advice(c.dimms, c.measured_bps.or(c.total_bps)) else {
        return;
    };
    let gain = channel_gain(c);
    if !waiting && gain.is_some_and(|g| g < FPS_RANGE_MIN_GAIN) {
        v.push(Advice {
            text: format!(
                "Adding memory channels would gain little here (about {:.0}% more FPS at most).",
                gain.unwrap_or(0.0) * 100.0
            ),
            fps_range: None,
        });
        return;
    }
    v.push(a);
    if let Some((lo, hi)) = fps_range(c) {
        v.push(Advice {
            text: format!("Filling the empty memory channels could raise FPS from {:.0} to roughly {lo:.0}-{hi:.0}.", c.fps_avg),
            fps_range: Some((lo, hi)),
        });
    }
}

struct Channels<'a> {
    total: usize,
    populated: usize,
    /// One empty slot locator per empty channel.
    empties: Vec<String>,
    sample: &'a DimmInfo,
    /// Peak bytes/s of one channel at the sample module's speed.
    channel_peak: u64,
}

fn channels(dimms: &[DimmInfo]) -> Option<Channels<'_>> {
    let sample = dimms.iter().find(|d| d.populated)?;
    if dimms.iter().any(|d| d.channel.is_none()) {
        return None;
    }
    let mut keys: Vec<(u8, char)> = dimms
        .iter()
        .map(|d| (d.socket, d.channel.unwrap_or('?')))
        .collect();
    keys.sort_unstable();
    keys.dedup();
    let mut populated = 0;
    let mut empties = Vec::new();
    for k in &keys {
        let in_ch = || {
            dimms
                .iter()
                .filter(move |d| (d.socket, d.channel.unwrap_or('?')) == *k)
        };
        if in_ch().any(|d| d.populated) {
            populated += 1;
        } else if let Some(slot) = in_ch().min_by_key(|d| d.slot.unwrap_or(u8::MAX)) {
            empties.push(slot.device_locator.clone());
        }
    }
    Some(Channels {
        total: keys.len(),
        populated,
        empties,
        sample,
        channel_peak: sample.peak_bytes_per_sec(),
    })
}

fn gbps(bps: f64) -> f64 {
    bps / 1e9
}

/// "You use 1 of 4 memory channels. Add 3 sticks matching yours (...) in A1, C1, D1. ..." or None when
/// all channels are populated, the board layout is unknown, or nothing is installed.
pub fn channel_advice(dimms: &[DimmInfo], measured_bps: Option<f64>) -> Option<Advice> {
    let ch = channels(dimms)?;
    if ch.populated >= ch.total || ch.empties.is_empty() {
        return None;
    }
    let s = ch.sample;
    let gb = (s.capacity_bytes as f64 / (1u64 << 30) as f64).round() as u64;
    let mts = if s.configured_speed_mts > 0 {
        s.configured_speed_mts
    } else {
        s.speed_mts
    };
    let ty = if s.memory_type.is_empty() {
        "DDR"
    } else {
        s.memory_type.as_str()
    };
    let reg = if s.registered { " RDIMM" } else { "" };
    let part = s.part_number.trim();
    let part = if part.is_empty() { "unknown" } else { part };
    let n = ch.empties.len();
    let mut text = format!(
        "You use {} of {} memory channels. Add {} {} matching yours ({gb} GB {ty}-{mts}{reg}, part {part}) in {}.",
        ch.populated,
        ch.total,
        n,
        if n == 1 { "stick" } else { "sticks" },
        ch.empties.join(", ")
    );
    let possible = ch.channel_peak as f64 * ch.total as f64;
    if let Some(m) = measured_bps {
        text.push_str(&format!(
            " Your measured RAM speed: {:.0} GB/s of ~{:.0} GB/s possible.",
            gbps(m),
            gbps(possible)
        ));
    }
    Some(Advice {
        text,
        fps_range: None,
    })
}

/// Predicted (low, high) FPS after filling the empty channels, ignoring the minimum-gain gate.
/// None when it cannot be predicted (no curve, board layout, share, or events were lost).
fn predict_fps(c: &AdviceCtx) -> Option<(f64, f64)> {
    if !matches!(
        c.verdict,
        GameVerdict::CpuWaitingRam | GameVerdict::CpuMainThread | GameVerdict::CpuChain
    ) || c.events_lost != 0
    {
        return None;
    }
    let curve = c.curve.filter(|p| !p.is_empty())?;
    let hi_share = f64::from(c.ram_share?);
    let lo_share = c
        .ram_low
        .map_or(hi_share * FPS_RANGE_LOW_FACTOR, f64::from)
        .min(hi_share);
    let bps = c.total_bps?;
    let ch = channels(c.dimms)?;
    if ch.populated == 0 || c.frame_ms <= 0.0 || c.fps_avg <= 0.0 {
        return None;
    }
    let cur = f64::from(c.fps_avg);
    if ch.populated >= ch.total {
        return Some((cur, cur));
    }
    let idle = curve
        .iter()
        .filter(|p| p.dram_ns.is_some())
        .min_by(|a, b| a.bytes_per_sec.total_cmp(&b.bytes_per_sec))
        .and_then(|p| p.dram_ns)?;
    let ratio = ch.total as f64 / ch.populated as f64; // channels after / before
    let ns_now = expected_dram_ns(curve, idle, bps);
    let ns_new = expected_dram_ns(curve, idle, bps / ratio);
    if ns_now <= 0.0 || ns_new >= ns_now {
        return Some((cur, cur));
    }
    let frame_ms = f64::from(c.frame_ms);
    let crit_ms = f64::from(c.main_busy) * frame_ms;
    let predict = |s: f64| {
        let dt = s * (1.0 - ns_new / ns_now);
        let mut new_ms = (frame_ms - dt).max(0.1);
        new_ms = new_ms.max(f64::from(c.gpu_util) * frame_ms); // GPU time floor
        let mut fps = 1000.0 / new_ms;
        if let Some(cap) = c.cap_fps {
            fps = fps.min(f64::from(cap));
        }
        fps
    };
    Some((predict(lo_share * crit_ms), predict(hi_share * crit_ms)))
}

/// Predicted FPS gain (fraction, 0.0 = none) of filling channels; None when it cannot be predicted.
pub fn channel_gain(c: &AdviceCtx) -> Option<f64> {
    let (_, hi) = predict_fps(c)?;
    Some((hi / f64::from(c.fps_avg) - 1.0).max(0.0))
}

/// Defensible FPS range for filling channels (docs "What would help with numbers"); only when the
/// predicted gain is at least `FPS_RANGE_MIN_GAIN`.
pub fn fps_range(c: &AdviceCtx) -> Option<(f32, f32)> {
    let (lo, hi) = predict_fps(c)?;
    let cur = f64::from(c.fps_avg);
    (hi >= cur * (1.0 + FPS_RANGE_MIN_GAIN)).then_some((lo.max(cur) as f32, hi as f32))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub fn dimm(loc: &str, ch: char, slot: u8, populated: bool) -> DimmInfo {
        DimmInfo {
            populated,
            device_locator: loc.into(),
            channel: Some(ch),
            slot: Some(slot),
            capacity_bytes: if populated { 32 << 30 } else { 0 },
            speed_mts: 2400,
            configured_speed_mts: 2400,
            part_number: "M393A4K40BB1".into(),
            memory_type: "DDR4".into(),
            registered: true,
            ..Default::default()
        }
    }

    pub fn one_of_four() -> Vec<DimmInfo> {
        vec![
            dimm("A1", 'A', 1, true),
            dimm("B1", 'B', 1, false),
            dimm("C1", 'C', 1, false),
            dimm("D1", 'D', 1, false),
        ]
    }

    #[test]
    fn one_of_four_channels() {
        let a = channel_advice(&one_of_four(), Some(15e9)).unwrap();
        assert!(
            a.text.starts_with("You use 1 of 4 memory channels."),
            "{}",
            a.text
        );
        assert!(a.text.contains("Add 3 sticks"), "{}", a.text);
        assert!(a.text.contains("B1, C1, D1"), "{}", a.text);
        assert!(
            a.text.contains("32 GB DDR4-2400 RDIMM, part M393A4K40BB1"),
            "{}",
            a.text
        );
        assert!(a.text.contains("15 GB/s of ~77 GB/s"), "{}", a.text);
    }

    #[test]
    fn fully_populated_has_no_advice() {
        let d: Vec<_> = ["A", "B", "C", "D"]
            .iter()
            .map(|c| dimm(&format!("{c}1"), c.chars().next().unwrap(), 1, true))
            .collect();
        assert!(channel_advice(&d, None).is_none());
        assert!(channel_advice(&[], None).is_none());
    }

    #[test]
    fn second_slot_on_populated_channel_is_not_advice() {
        let d = vec![dimm("A1", 'A', 1, true), dimm("A2", 'A', 2, false)];
        assert!(channel_advice(&d, None).is_none());
    }

    #[test]
    fn prefers_lowest_empty_slot_and_singular() {
        let d = vec![
            dimm("A1", 'A', 1, true),
            dimm("B2", 'B', 2, false),
            dimm("B1", 'B', 1, false),
        ];
        let a = channel_advice(&d, None).unwrap();
        assert!(
            a.text.contains("Add 1 stick matching") && a.text.contains("in B1."),
            "{}",
            a.text
        );
    }

    fn curve() -> Vec<CurvePoint> {
        vec![
            CurvePoint {
                threads: 1,
                bytes_per_sec: 10e9,
                dram_ns: Some(90.0),
            },
            CurvePoint {
                threads: 2,
                bytes_per_sec: 20e9,
                dram_ns: Some(130.0),
            },
            CurvePoint {
                threads: 4,
                bytes_per_sec: 40e9,
                dram_ns: Some(300.0),
            },
        ]
    }

    fn ctx<'a>(v: GameVerdict, curve: &'a [CurvePoint], dimms: &'a [DimmInfo]) -> AdviceCtx<'a> {
        AdviceCtx {
            verdict: v,
            ram_share: Some(0.5),
            ram_low: None,
            frame_ms: 20.0,
            main_busy: 0.95,
            gpu_util: 0.5,
            fps_avg: 50.0,
            cap_fps: None,
            total_bps: Some(16e9),
            measured_bps: Some(16e9),
            curve: Some(curve),
            events_lost: 0,
            dimms,
            stutter_app: None,
        }
    }

    #[test]
    fn fps_range_when_defensible() {
        let (c, d) = (curve(), one_of_four());
        let a = advice_for(&ctx(GameVerdict::CpuWaitingRam, &c, &d));
        let r = a.iter().find_map(|x| x.fps_range).expect("range");
        assert!(r.0 >= 50.0 && r.1 > r.0 && r.1 < 100.0, "{r:?}");
        assert!(a.iter().any(|x| x.text.contains("memory channels")));
    }

    #[test]
    fn fps_range_refused_cases() {
        let (c, d) = (curve(), one_of_four());
        for v in [
            GameVerdict::Gpu,
            GameVerdict::Capped,
            GameVerdict::CpuAllCores,
            GameVerdict::Stutters,
        ] {
            let a = advice_for(&ctx(v, &c, &d));
            assert!(a.iter().all(|x| x.fps_range.is_none()), "{v:?}");
            assert!(
                a.iter().all(|x| !x.text.contains("memory channels")),
                "{v:?}"
            );
        }
        let mut x = ctx(GameVerdict::CpuWaitingRam, &c, &d);
        x.events_lost = 3;
        assert!(fps_range(&x).is_none());
        let mut x = ctx(GameVerdict::CpuWaitingRam, &[], &d);
        x.curve = None;
        assert!(fps_range(&x).is_none());
        let mut x = ctx(GameVerdict::CpuWaitingRam, &c, &d);
        x.ram_share = None;
        assert!(fps_range(&x).is_none());
        // Fully populated board: nothing to gain.
        let full: Vec<_> = ["A", "B"]
            .iter()
            .map(|c| dimm("x", c.chars().next().unwrap(), 1, true))
            .collect();
        assert!(fps_range(&ctx(GameVerdict::CpuWaitingRam, &c, &full)).is_none());
    }

    #[test]
    fn fps_range_clamped_by_cap_and_gpu() {
        let (c, d) = (curve(), one_of_four());
        let mut x = ctx(GameVerdict::CpuWaitingRam, &c, &d);
        x.ram_share = Some(0.8);
        x.fps_avg = 45.0;
        x.frame_ms = 22.2;
        assert!(fps_range(&x).unwrap().1 > 50.0);
        x.cap_fps = Some(50.0);
        let r = fps_range(&x).unwrap();
        assert!(r.1 <= 50.0);
        let mut x = ctx(GameVerdict::CpuWaitingRam, &c, &d);
        x.gpu_util = 1.0; // GPU time = frame time: nothing to gain
        assert!(fps_range(&x).is_none());
    }

    #[test]
    fn mid_ram_share_cpu_main_thread_gets_channel_advice_low_does_not() {
        let (c, d) = (curve(), one_of_four());
        let mut x = ctx(GameVerdict::CpuMainThread, &c, &d);
        x.ram_share = Some(0.05);
        assert!(
            advice_for(&x)
                .iter()
                .all(|a| !a.text.contains("memory channels"))
        );
        // Mid share but the predicted gain is below 10%: says it would gain little, no range.
        x.ram_share = Some(0.2);
        let a = advice_for(&x);
        assert!(
            a.iter().any(|a| a.text.contains("would gain little")),
            "{a:?}"
        );
        assert!(a.iter().all(|a| a.fps_range.is_none()));
        // Large share: real advice.
        x.ram_share = Some(0.6);
        assert!(
            advice_for(&x)
                .iter()
                .any(|a| a.text.contains("You use 1 of 4 memory channels"))
        );
    }

    #[test]
    fn stutter_advice_names_app() {
        let mut x = ctx(GameVerdict::Stutters, &[], &[]);
        x.stutter_app = Some("chrome.exe");
        assert!(advice_for(&x)[0].text.contains("chrome.exe"));
    }
}
