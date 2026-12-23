//! Cuts a stream of sound into spoken pieces at the pauses. Silence never
//! leaves this file, so it costs no transcription.

use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

pub const RATE: usize = 16_000;
/// 20 ms.
pub const FRAME: usize = RATE / 50;
const FRAME_TIME: Duration = Duration::from_millis(20);
/// A pause this long ends a piece (500 ms).
const PAUSE: usize = 25;
/// Kept before the first loud frame, so a soft first letter is not lost.
const LEAD: usize = 12;
/// Kept after the last loud frame.
const TAIL: usize = 10;
/// Less voice than this is a click or a knock.
const MIN_VOICE: usize = 12;
/// 9 seconds: whisper runs with a window of about 10.
pub const MAX_PIECE: usize = 450;
/// How long the room may still echo after the computer went quiet.
const ECHO: usize = 25;
const QUIETEST: f32 = 0.004;
const LOUDEST: f32 = 0.05;

#[derive(Debug, Clone, PartialEq)]
pub struct Piece {
    pub samples: Vec<i16>,
    /// The computer itself was playing sound at the time.
    pub mixed: bool,
    /// When the last voice in it was heard.
    pub ended: Instant,
}

pub struct Cutter {
    rest: Vec<i16>,
    /// Sound since the start of the piece, or the lead before one.
    frames: VecDeque<(f32, Vec<i16>)>,
    talking: bool,
    voice: usize,
    quiet: usize,
    floor: f32,
    mixed: bool,
    echo: usize,
}

impl Default for Cutter {
    fn default() -> Self {
        Self { rest: Vec::new(), frames: VecDeque::new(), talking: false, voice: 0, quiet: 0, floor: 0.002, mixed: false, echo: 0 }
    }
}

fn level(samples: &[i16]) -> f32 {
    let sum: f64 = samples.iter().map(|s| f64::from(*s).powi(2)).sum();
    ((sum / samples.len().max(1) as f64).sqrt() / 32768.0) as f32
}

impl Cutter {
    /// Somebody is speaking, or stopped less than a pause ago.
    pub fn talking(&self) -> bool {
        self.talking
    }

    /// Add sound; `playing` says whether the computer was making sound itself.
    pub fn push(&mut self, samples: &[i16], playing: bool) -> Vec<Piece> {
        self.rest.extend_from_slice(samples);
        let mut done = Vec::new();
        let whole = self.rest.len() / FRAME * FRAME;
        let sound: Vec<i16> = self.rest.drain(..whole).collect();
        for frame in sound.as_chunks::<FRAME>().0 {
            done.extend(self.frame(frame, playing));
        }
        done
    }

    fn frame(&mut self, frame: &[i16], playing: bool) -> Option<Piece> {
        self.echo = if playing { ECHO } else { self.echo.saturating_sub(1) };
        let level = level(frame);
        let loud = level > (self.floor * 3.0).clamp(QUIETEST, LOUDEST);
        // Follow the room's own noise: down fast, up slowly, slower while someone speaks.
        self.floor = if level < self.floor {
            (self.floor + level) / 2.0
        } else {
            self.floor * if self.talking { 1.001 } else { 1.005 }
        }
        .clamp(0.0005, LOUDEST);
        self.frames.push_back((level, frame.to_vec()));
        if !self.talking {
            while self.frames.len() > LEAD + 1 {
                self.frames.pop_front();
            }
            if !loud {
                return None;
            }
            self.talking = true;
            self.voice = 0;
            self.quiet = 0;
            self.mixed = false;
        }
        self.mixed |= self.echo > 0;
        if loud {
            self.voice += 1;
            self.quiet = 0;
        } else {
            self.quiet += 1;
        }
        if self.quiet >= PAUSE {
            let keep = self.frames.len() - (PAUSE - TAIL);
            let piece = self.take(keep, PAUSE as u32);
            self.frames.clear();
            self.talking = false;
            return piece;
        }
        if self.frames.len() >= MAX_PIECE {
            // No pause for a long time: cut at the quietest moment of the last two seconds.
            let from = self.frames.len() - 100;
            let at = (from..self.frames.len()).min_by(|a, b| self.frames[*a].0.total_cmp(&self.frames[*b].0)).unwrap_or(from);
            let behind = (self.frames.len() - at) as u32;
            let piece = self.take(at, behind);
            self.voice = self.frames.len();
            self.mixed = self.echo > 0 || piece.as_ref().is_some_and(|p| p.mixed);
            return piece;
        }
        None
    }

    /// The first `count` frames as a piece whose voice ended `behind` frames ago.
    fn take(&mut self, count: usize, behind: u32) -> Option<Piece> {
        let samples: Vec<i16> = self.frames.drain(..count).flat_map(|(_, f)| f).collect();
        (self.voice >= MIN_VOICE).then(|| Piece {
            samples,
            mixed: self.mixed,
            ended: Instant::now().checked_sub(FRAME_TIME * behind).unwrap_or_else(Instant::now),
        })
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// A humming "voice" of the given length and loudness.
    pub fn voice(ms: usize, loudness: f32) -> Vec<i16> {
        (0..RATE * ms / 1000)
            .map(|i| ((i as f32 * 0.09).sin() * loudness * 32767.0) as i16)
            .collect()
    }
    pub fn silence(ms: usize) -> Vec<i16> {
        vec![0; RATE * ms / 1000]
    }
    fn ms(piece: &Piece) -> usize {
        piece.samples.len() * 1000 / RATE
    }

    #[test]
    fn cuts_at_pauses_and_drops_silence() {
        let mut cutter = Cutter::default();
        assert!(cutter.push(&silence(5000), false).is_empty());
        let sound = [voice(1000, 0.2), silence(300), voice(700, 0.2), silence(800), voice(600, 0.2), silence(800)].concat();
        // Arrives in odd sizes, as from a sound card.
        let pieces: Vec<Piece> = sound.chunks(441).flat_map(|c| cutter.push(c, false)).collect();
        assert_eq!(pieces.len(), 2, "a short breath does not cut, a pause does");
        assert!((2000..2600).contains(&ms(&pieces[0])), "{}", ms(&pieces[0]));
        assert!((600..1100).contains(&ms(&pieces[1])), "{}", ms(&pieces[1]));
        assert!(!cutter.talking());
        assert!(pieces.iter().all(|p| !p.mixed));
    }

    #[test]
    fn ignores_clicks_and_steady_noise() {
        let mut cutter = Cutter::default();
        assert!(cutter.push(&[silence(200), voice(60, 0.5), silence(1000)].concat(), false).is_empty());
        // A fan: heard at first, then learned as the sound of the room.
        let mut last = 0;
        for second in 0..60 {
            if !cutter.push(&voice(1000, 0.008), false).is_empty() {
                last = second;
            }
        }
        assert!(last < 40, "still cutting pieces of a fan after {last} s");
        assert!(!cutter.talking());
        assert_eq!(cutter.push(&[voice(900, 0.2), voice(900, 0.008)].concat(), false).len(), 1);
    }

    #[test]
    fn long_speech_is_cut_without_losing_any() {
        let mut cutter = Cutter::default();
        let mut sound = voice(12_000, 0.3);
        // A dip at 8.5 s is the best place to cut.
        sound[RATE * 8500 / 1000..RATE * 8540 / 1000].fill(0);
        sound.extend(silence(600));
        let pieces = cutter.push(&sound, false);
        assert_eq!(pieces.len(), 2);
        assert!((8450..8560).contains(&ms(&pieces[0])), "{}", ms(&pieces[0]));
        assert!(pieces.iter().all(|p| p.samples.len() <= MAX_PIECE * FRAME));
        assert!(ms(&pieces[0]) + ms(&pieces[1]) >= 12_000);
    }

    #[test]
    fn marks_speech_mixed_with_the_computers_own_sound() {
        let mut cutter = Cutter::default();
        cutter.push(&silence(400), true);
        // The echo of a sound that just ended still counts.
        let near = cutter.push(&[silence(200), voice(600, 0.2), silence(600)].concat(), false);
        assert!(near[0].mixed);
        let clear = cutter.push(&[silence(800), voice(600, 0.2), silence(600)].concat(), false);
        assert!(!clear[0].mixed);
        cutter.push(&voice(500, 0.2), false);
        cutter.push(&voice(40, 0.2), true);
        let during = cutter.push(&[voice(500, 0.2), silence(600)].concat(), false);
        assert!(during[0].mixed);
    }
}
