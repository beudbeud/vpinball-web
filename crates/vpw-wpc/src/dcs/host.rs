//! The sound board as the rest of the machine sees it: run in step with the
//! main processor, or on a thread of its own.
//!
//! The DCS processor is most of the cost of a machine that carries one, and
//! the main processor hardly ever looks at it once the game has booted. So its
//! work can be queued and done elsewhere, with the same result: every command
//! keeps its place among the clock cycles, and whoever reads the board first
//! finishes what is queued. What the player hears does not depend on how the
//! two threads were scheduled either, because each piece of audio is handed
//! over a fixed number of requests after the one it answers.

use std::collections::VecDeque;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;

use super::{AudioStats, Dcs};

/// How many requests later audio is handed over. The game asks once per
/// millisecond of table time and runs a whole display frame of them at once,
/// so this leaves the other thread a frame to do the work in.
const AUDIO_DELAY: usize = 20;

/// Cycles of the main processor that may pile up when nobody asks for audio.
const MOST_OWED_CYCLES: u32 = 20_000;

enum Work {
    Advance(u32),
    Command(u8),
    HostReset,
    Reset,
    TakeAudio(u32),
}

pub enum SoundBoard {
    InStep(Box<Dcs>),
    OnThread(ThreadedBoard),
}

impl SoundBoard {
    /// Moves the board to a thread of its own. It stays in step where the
    /// platform has no threads.
    pub fn on_own_thread(self) -> Self {
        match self {
            Self::InStep(board) if cfg!(not(target_arch = "wasm32")) => ThreadedBoard::start(board),
            board => board,
        }
    }

    pub fn advance(&mut self, cycles: u32) {
        match self {
            Self::InStep(board) => board.advance(cycles),
            Self::OnThread(board) => board.advance(cycles),
        }
    }

    pub fn command(&mut self, byte: u8) {
        match self {
            Self::InStep(board) => board.command(byte),
            Self::OnThread(board) => board.queue(Work::Command(byte)),
        }
    }

    pub fn host_reset(&mut self) {
        match self {
            Self::InStep(board) => board.host_reset(),
            Self::OnThread(board) => board.queue(Work::HostReset),
        }
    }

    pub fn reset(&mut self) {
        match self {
            Self::InStep(board) => board.reset(),
            Self::OnThread(board) => board.queue(Work::Reset),
        }
    }

    pub fn status(&mut self) -> u8 {
        match self {
            Self::InStep(board) => board.status(),
            Self::OnThread(board) => board.up_to_date(|board| board.status()),
        }
    }

    pub fn read_reply(&mut self) -> u8 {
        match self {
            Self::InStep(board) => board.read_reply(),
            Self::OnThread(board) => board.up_to_date(Dcs::read_reply),
        }
    }

    pub fn take_audio_at(&mut self, rate: u32) -> Vec<f32> {
        match self {
            Self::InStep(board) => board.take_audio_at(rate),
            Self::OnThread(board) => board.take_audio_at(rate),
        }
    }

    /// The counters, up to the last request the board has been given.
    pub fn audio_stats(&self) -> AudioStats {
        match self {
            Self::InStep(board) => board.audio_stats(),
            Self::OnThread(board) => board.shared.finish(|board| board.audio_stats()),
        }
    }
}

pub struct ThreadedBoard {
    shared: Arc<Shared>,
    worker: Option<JoinHandle<()>>,
    /// Cycles run by the main processor and not queued yet.
    owed: u32,
    /// Requests for audio whose answer has not been handed over.
    awaited: usize,
}

struct Shared {
    queue: Mutex<Queue>,
    work_arrived: Condvar,
    /// Work is only taken from the queue with this held, which is what keeps
    /// it in order whichever thread does it.
    board: Mutex<Box<Dcs>>,
    /// Audio ready to be handed over. Apart from the board, so that taking it
    /// does not wait for the work under way.
    audio: Mutex<VecDeque<Vec<f32>>>,
}

#[derive(Default)]
struct Queue {
    work: VecDeque<Work>,
    closed: bool,
}

impl ThreadedBoard {
    fn start(board: Box<Dcs>) -> SoundBoard {
        let shared = Arc::new(Shared {
            queue: Mutex::default(),
            work_arrived: Condvar::new(),
            board: Mutex::new(board),
            audio: Mutex::default(),
        });
        let worker = std::thread::Builder::new()
            .name("sound board".into())
            .spawn({
                let shared = shared.clone();
                move || shared.work_until_closed()
            });
        SoundBoard::OnThread(Self {
            shared,
            // Without it, whoever asks for audio does all the work.
            worker: worker.ok(),
            owed: 0,
            awaited: 0,
        })
    }

    fn advance(&mut self, cycles: u32) {
        self.owed += cycles;
        if self.owed >= MOST_OWED_CYCLES {
            self.queue_owed();
        }
    }

    fn queue_owed(&mut self) {
        let cycles = std::mem::take(&mut self.owed);
        if cycles != 0 {
            self.shared.push(Work::Advance(cycles));
        }
    }

    fn queue(&mut self, work: Work) {
        self.queue_owed();
        self.shared.push(work);
    }

    fn up_to_date<T>(&mut self, read: impl FnOnce(&mut Dcs) -> T) -> T {
        self.queue_owed();
        self.shared.finish(read)
    }

    fn take_audio_at(&mut self, rate: u32) -> Vec<f32> {
        self.queue(Work::TakeAudio(rate));
        self.awaited += 1;
        if self.awaited <= AUDIO_DELAY {
            return Vec::new();
        }
        self.awaited -= 1;
        self.shared.next_audio()
    }
}

impl Drop for ThreadedBoard {
    fn drop(&mut self) {
        let mut queue = lock(&self.shared.queue);
        queue.closed = true;
        queue.work.clear();
        drop(queue);
        self.shared.work_arrived.notify_one();
        if let Some(worker) = self.worker.take() {
            // A worker that panicked has already said so.
            let _ = worker.join();
        }
    }
}

impl Shared {
    fn push(&self, work: Work) {
        lock(&self.queue).work.push_back(work);
        self.work_arrived.notify_one();
    }

    fn work_until_closed(&self) {
        loop {
            let mut queue = lock(&self.queue);
            while queue.work.is_empty() && !queue.closed {
                queue = self
                    .work_arrived
                    .wait(queue)
                    .unwrap_or_else(PoisonError::into_inner);
            }
            if queue.closed {
                return;
            }
            drop(queue);
            // One piece at a time, so a reader in a hurry gets its turn.
            self.do_next(&mut lock(&self.board));
        }
    }

    /// Does the oldest piece of work, and says whether there was one.
    fn do_next(&self, board: &mut Dcs) -> bool {
        let Some(work) = lock(&self.queue).work.pop_front() else {
            return false;
        };
        match work {
            Work::Advance(cycles) => board.advance(cycles),
            Work::Command(byte) => board.command(byte),
            Work::HostReset => board.host_reset(),
            Work::Reset => board.reset(),
            Work::TakeAudio(rate) => {
                let audio = board.take_audio_at(rate);
                lock(&self.audio).push_back(audio);
            }
        }
        true
    }

    fn finish<T>(&self, read: impl FnOnce(&mut Dcs) -> T) -> T {
        let mut board = lock(&self.board);
        while self.do_next(&mut board) {}
        read(&mut board)
    }

    /// The oldest audio not handed over, made here if the thread is late.
    fn next_audio(&self) -> Vec<f32> {
        loop {
            // A statement of its own: the lock must be gone before the work.
            let ready = lock(&self.audio).pop_front();
            if let Some(audio) = ready {
                return audio;
            }
            let mut board = lock(&self.board);
            // The thread may have finished it while this one waited.
            if lock(&self.audio).is_empty() && !self.do_next(&mut board) {
                return Vec::new();
            }
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}
