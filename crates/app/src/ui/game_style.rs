//! Verdict titles and colours for the game-bottleneck UI. Mirrors the table in
//! docs/GAME_BOTTLENECK.md ("Verdicts"); the wording of reasons/advice comes from the model.

use egui::Color32;
use model::{Confidence, GameVerdict};

use super::theme::*;

#[cfg(test)]
pub const ALL_VERDICTS: [GameVerdict; 11] = [
    GameVerdict::Capped,
    GameVerdict::Gpu,
    GameVerdict::CpuMainThread,
    GameVerdict::CpuWaitingRam,
    GameVerdict::CpuAllCores,
    GameVerdict::CpuChain,
    GameVerdict::EngineLimited,
    GameVerdict::RamSpace,
    GameVerdict::Vram,
    GameVerdict::Stutters,
    GameVerdict::NotSure,
];

/// Plain-text title of the verdict (spec table).
pub fn title(v: GameVerdict) -> &'static str {
    match v {
        GameVerdict::Capped => "Running at its frame limit",
        GameVerdict::Gpu => "Your graphics card is the limit",
        GameVerdict::CpuMainThread => "The game's main CPU thread is the limit",
        GameVerdict::CpuWaitingRam => "The CPU is waiting on RAM speed",
        GameVerdict::CpuAllCores => "All CPU cores are busy",
        GameVerdict::CpuChain => "Graphics card is waiting on the CPU",
        GameVerdict::EngineLimited => "The game is waiting on itself",
        GameVerdict::RamSpace => "Running out of RAM space",
        GameVerdict::Vram => "Running out of graphics memory",
        GameVerdict::Stutters => "Smooth mostly, with stutters",
        GameVerdict::NotSure => "Not sure yet",
    }
}

/// Short noun phrase for compact places ("Limit: graphics card").
pub fn short(v: GameVerdict) -> &'static str {
    match v {
        GameVerdict::Capped => "frame limit",
        GameVerdict::Gpu => "graphics card",
        GameVerdict::CpuMainThread => "main CPU thread",
        GameVerdict::CpuWaitingRam => "waiting on RAM speed",
        GameVerdict::CpuAllCores => "all CPU cores",
        GameVerdict::CpuChain => "CPU chain",
        GameVerdict::EngineLimited => "game waits on itself",
        GameVerdict::RamSpace => "RAM space",
        GameVerdict::Vram => "graphics memory",
        GameVerdict::Stutters => "stutters",
        GameVerdict::NotSure => "not sure yet",
    }
}

/// Grey-blue of the "game waits on itself" verdict.
const ENGINE: Color32 = Color32::from_rgb(0x7F, 0x93, 0xB0);

/// The confidence chip is only meaningful for a real verdict with a known confidence.
pub fn show_confidence(v: GameVerdict, c: Option<Confidence>) -> bool {
    c.is_some() && v != GameVerdict::NotSure
}

pub fn color(v: GameVerdict) -> Color32 {
    match v {
        GameVerdict::Capped => GREEN,
        GameVerdict::Gpu => VIOLET,
        GameVerdict::CpuMainThread | GameVerdict::CpuAllCores | GameVerdict::CpuChain => ORANGE,
        GameVerdict::EngineLimited => ENGINE,
        GameVerdict::CpuWaitingRam => CYAN,
        GameVerdict::RamSpace | GameVerdict::Vram => AMBER,
        GameVerdict::Stutters => YELLOW,
        GameVerdict::NotSure => DIM,
    }
}

/// "Clearly" / "Probably" / "Not sure".
pub fn confidence_word(c: Option<Confidence>) -> &'static str {
    match c {
        Some(Confidence::High) => "Clearly",
        Some(Confidence::Medium) => "Probably",
        Some(Confidence::Low) | None => "Not sure",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ram_is_never_alone() {
        for v in ALL_VERDICTS {
            for s in [title(v), short(v)] {
                for (i, _) in s.match_indices("RAM") {
                    let rest = &s[i + 3..];
                    assert!(rest.starts_with(" speed") || rest.starts_with(" space"), "bare RAM in {s:?}");
                }
            }
        }
    }

    #[test]
    fn confidence_words() {
        assert_eq!(confidence_word(Some(Confidence::High)), "Clearly");
        assert_eq!(confidence_word(Some(Confidence::Medium)), "Probably");
        assert_eq!(confidence_word(None), "Not sure");
    }
}
