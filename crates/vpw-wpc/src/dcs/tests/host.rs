use super::synthetic_board;
use crate::dcs::host::SoundBoard;

/// A board that plays a sawtooth out of its memory.
fn playing_board() -> SoundBoard {
    let mut board = synthetic_board();
    for (index, word) in board.data.iter_mut().enumerate() {
        *word = (index as u16).wrapping_mul(97);
    }
    board.control[31] = 0x800;
    board.control[15] = 2;
    board.control[17] = 9;
    board.cpu.modify[0] = 1;
    board.cpu.length[0] = 480;
    board.start_transmit();
    SoundBoard::InStep(board)
}

/// Plays for a while with commands, resets and reads, and returns what the
/// host saw and what the player heard.
fn session(mut board: SoundBoard) -> (Vec<u8>, Vec<f32>) {
    let mut seen = Vec::new();
    let mut heard = Vec::new();
    for step in 0..400u32 {
        for _ in 0..500 {
            board.advance(4);
        }
        match step % 50 {
            7 => board.command(step as u8),
            20 => seen.push(board.status()),
            31 => seen.push(board.read_reply()),
            _ => {}
        }
        if step == 300 {
            board.host_reset();
        }
        heard.extend(board.take_audio_at(48_000));
    }
    let stats = board.audio_stats();
    seen.extend([stats.commands as u8, stats.resets as u8]);
    (seen, heard)
}

#[test]
fn a_board_on_its_own_thread_plays_the_same_a_little_later() {
    let (seen, heard) = session(playing_board());
    let (seen_threaded, heard_threaded) = session(playing_board().on_own_thread());
    assert_eq!(seen, seen_threaded);
    assert!(heard.iter().any(|sample| *sample != 0.0));
    let late = heard.len() - heard_threaded.len();
    // Twenty milliseconds, give or take the resampler's rounding.
    assert!((955..=965).contains(&late), "{late} samples late");
    assert_eq!(heard[..heard_threaded.len()], heard_threaded);
}
