//! The mixer only accepts finite, locally synthesized cues. No files, URLs or volume APIs.
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SoundKind {
    Done,
    Waiting,
    Chat,
    Review,
    Error,
    Download,
}
impl SoundKind {
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "done" => Self::Done,
            "waiting" => Self::Waiting,
            "chat" => Self::Chat,
            "review" => Self::Review,
            "error" => Self::Error,
            "download" => Self::Download,
            _ => return None,
        })
    }
    pub(super) fn keys(self) -> (&'static str, &'static str) {
        match self {
            Self::Done => ("soundVolumeDone", "soundToneDone"),
            Self::Waiting => ("soundVolumeWaiting", "soundToneWaiting"),
            Self::Chat => ("soundVolumeChat", "soundToneChat"),
            Self::Review => ("soundVolumeReview", "soundToneReview"),
            Self::Error => ("soundVolumeError", "soundToneError"),
            Self::Download => ("soundVolumeDownload", "soundToneDownload"),
        }
    }
    pub(super) fn host_event(self) -> bool {
        matches!(self, Self::Error | Self::Download)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Tone {
    Chime,
    Bell,
    Pulse,
}
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Cue {
    gain: u16,
    tone: Tone,
}
impl Cue {
    pub(super) fn configured(
        enabled: bool,
        muted: bool,
        master: u64,
        level: u64,
        tone: &str,
    ) -> Option<Self> {
        if !enabled || muted || !(1..=100).contains(&master) || !(1..=100).contains(&level) {
            return None;
        }
        let tone = match tone {
            "chime" => Tone::Chime,
            "bell" => Tone::Bell,
            "pulse" => Tone::Pulse,
            _ => return None,
        };
        Some(Self {
            gain: (master * level) as u16,
            tone,
        })
    }

    /// 16-bit mono PCM, < 12 KiB. Scale samples, never the machine or session volume.
    pub(crate) fn wave(self) -> Vec<u8> {
        const RATE: u32 = 22_050;
        let (notes, millis): (&[f32], u32) = match self.tone {
            Tone::Chime => (&[622., 831.], 100),
            Tone::Bell => (&[740.], 215),
            Tone::Pulse => (&[440., 440.], 78),
        };
        let frames = RATE * millis / 1000;
        let bytes = frames * notes.len() as u32 * 2;
        let mut out = Vec::with_capacity(44 + bytes as usize);
        out.extend(b"RIFF");
        out.extend((36 + bytes).to_le_bytes());
        out.extend(b"WAVEfmt ");
        out.extend(16u32.to_le_bytes());
        out.extend(1u16.to_le_bytes());
        out.extend(1u16.to_le_bytes());
        out.extend(RATE.to_le_bytes());
        out.extend((RATE * 2).to_le_bytes());
        out.extend(2u16.to_le_bytes());
        out.extend(16u16.to_le_bytes());
        out.extend(b"data");
        out.extend(bytes.to_le_bytes());
        for hz in notes {
            for i in 0..frames {
                let t = i as f32 / RATE as f32;
                let phase = std::f32::consts::TAU * hz * t;
                // Smooth attacks and releases; bell has a quiet harmonic and longer decay.
                let wave = if self.tone == Tone::Bell {
                    (phase.sin() + 0.22 * (phase * 2.).sin()) / 1.22
                } else {
                    phase.sin()
                };
                let fraction = i as f32 / (frames - 1) as f32;
                let envelope = (t / 0.008).min(1.) * (1. - fraction).powi(2);
                let sample = (wave * envelope * f32::from(self.gain)).round() as i16;
                out.extend(sample.to_le_bytes());
            }
        }
        out
    }
}

pub(super) const MERGE: Duration = Duration::from_millis(800);
#[derive(Default)]
pub(super) struct Interval(Option<Instant>);
impl Interval {
    pub(super) fn reserve(&mut self, now: Instant) -> bool {
        if self
            .0
            .is_some_and(|last| now.saturating_duration_since(last) < MERGE)
        {
            return false;
        }
        self.0 = Some(now);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_known_events_and_local_tones_and_both_volume_levels_apply() {
        for (i, s) in ["done", "waiting", "chat", "review", "error", "download"]
            .into_iter()
            .enumerate()
        {
            let k = SoundKind::parse(s).unwrap();
            assert_eq!(k.host_event(), i >= 4);
            let (level, tone) = k.keys();
            let suffix = ["Done", "Waiting", "Chat", "Review", "Error", "Download"][i];
            assert_eq!(level, format!("soundVolume{suffix}"));
            assert_eq!(tone, format!("soundTone{suffix}"));
        }
        assert!(SoundKind::parse("file:///a").is_none());
        for (on, mute, master, level, kind) in [
            (false, false, 70, 80, "bell"),
            (true, true, 70, 80, "bell"),
            (true, false, 0, 80, "bell"),
            (true, false, 70, 0, "bell"),
            (true, false, 101, 80, "bell"),
            (true, false, 70, 101, "bell"),
            (true, false, 70, 80, "file:///a"),
        ] {
            assert!(Cue::configured(on, mute, master, level, kind).is_none());
        }
    }
    #[test]
    fn real_pcm_changes_amplitude_and_timbre_without_changing_system_volume() {
        let wave = |m, l, t| Cue::configured(true, false, m, l, t).unwrap().wave();
        let wav = wave(100, 100, "chime");
        assert_eq!(&wav[..4], b"RIFF");
        assert_eq!(&wav[8..16], b"WAVEfmt ");
        assert_eq!(&wav[36..40], b"data");
        assert_eq!(
            u32::from_le_bytes(wav[40..44].try_into().unwrap()) as usize,
            wav.len() - 44
        );
        let peak = |v: &[u8]| {
            v[44..]
                .chunks_exact(2)
                .map(|s| i16::from_le_bytes([s[0], s[1]]).unsigned_abs())
                .max()
                .unwrap()
        };
        let p = peak(&wav);
        let q = peak(&wave(50, 50, "chime"));
        assert!(p > 2_000 && (p as i32 - q as i32 * 4).abs() <= 3);
        assert_ne!(wav, wave(100, 100, "pulse"));
        assert_ne!(wav, wave(100, 100, "bell"));
        for t in ["chime", "pulse", "bell"] {
            let v = wave(100, 100, t);
            assert!(v.len() < 12 * 1024);
            assert_eq!(&v[44..46], &[0, 0]);
            assert_eq!(&v[v.len() - 2..], &[0, 0]);
        }
    }
    #[test]
    fn bursts_are_dropped_not_queued_or_replayed() {
        let now = Instant::now();
        let mut interval = Interval::default();
        assert!(interval.reserve(now));
        for i in 0..800 {
            assert!(!interval.reserve(now + Duration::from_millis(i)));
        }
        assert!(interval.reserve(now + MERGE));
    }
}
