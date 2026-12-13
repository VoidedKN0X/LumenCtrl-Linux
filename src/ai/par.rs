// SPDX-License-Identifier: GPL-3.0-only
//! A tiny persistent worker pool for the AI models. A model run is a few hundred operators, each
//! split over the cores; spawning threads per operator (std::thread::scope) costs more than many
//! of the operators themselves, so the workers stay alive, spin briefly between operators and
//! sleep on a condition variable otherwise. The calling thread works too.

use std::cell::Cell;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};

/// At most this many threads (the phone has 8 cores; more only adds memory traffic).
const MAX_THREADS: usize = 8;

struct Job {
    // Borrowed closure, valid until every task has finished (run() waits for that).
    f: *const (dyn Fn(usize) + Sync),
    n: usize,
    next: AtomicUsize,
    done: AtomicUsize,
    panicked: AtomicBool,
}

// The closure is Sync and outlives every use (see run()).
unsafe impl Send for Job {}
unsafe impl Sync for Job {}

struct Pool {
    threads: usize,
    // One job at a time.
    busy: Mutex<()>,
    state: Mutex<(u64, Option<Arc<Job>>)>,
    generation: AtomicU64,
    cv: Condvar,
}

thread_local! {
    static IN_POOL: Cell<bool> = const { Cell::new(false) };
}

fn pool() -> &'static Pool {
    static POOL: OnceLock<&'static Pool> = OnceLock::new();
    POOL.get_or_init(|| {
        let threads = std::env::var("LUMENCTRL_AI_THREADS")
            .ok()
            .and_then(|v| v.parse::<usize>().ok())
            .unwrap_or_else(|| std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4).min(MAX_THREADS))
            .max(1);
        let p: &'static Pool =
            Box::leak(Box::new(Pool { threads, busy: Mutex::new(()), state: Mutex::new((0, None)), generation: AtomicU64::new(0), cv: Condvar::new() }));
        for i in 1..threads {
            let _ = std::thread::Builder::new().name(format!("lumen-ai-{i}")).spawn(move || worker(p));
        }
        p
    })
}

fn work(job: &Job) {
    loop {
        let i = job.next.fetch_add(1, Ordering::AcqRel);
        if i >= job.n {
            break;
        }
        // SAFETY: task i is not finished, so run() is still waiting and the closure is alive.
        let f = unsafe { &*job.f };
        if catch_unwind(AssertUnwindSafe(|| f(i))).is_err() {
            job.panicked.store(true, Ordering::Release);
        }
        job.done.fetch_add(1, Ordering::AcqRel);
    }
}

fn worker(p: &'static Pool) {
    IN_POOL.with(|c| c.set(true));
    let mut seen = 0u64;
    loop {
        // Operators follow each other within microseconds during a model run: spin first.
        let mut spins = 0;
        while p.generation.load(Ordering::Acquire) == seen && spins < 40_000 {
            std::hint::spin_loop();
            spins += 1;
        }
        let job = {
            let mut s = p.state.lock().unwrap();
            while s.0 == seen {
                s = p.cv.wait(s).unwrap();
            }
            seen = s.0;
            s.1.clone()
        };
        if let Some(job) = job {
            work(&job);
        }
    }
}

/// Number of threads tasks are spread over.
pub fn threads() -> usize {
    pool().threads
}

/// Runs `f(0) .. f(n-1)` over the pool and returns when all have finished. Tasks are handed out
/// dynamically, so uneven tasks balance themselves. Nested calls run inline.
pub fn run(n: usize, f: &(dyn Fn(usize) + Sync)) {
    if n == 0 {
        return;
    }
    let p = pool();
    if n == 1 || p.threads == 1 || IN_POOL.with(|c| c.get()) {
        for i in 0..n {
            f(i);
        }
        return;
    }
    let _g = p.busy.lock().unwrap_or_else(|e| e.into_inner());
    // SAFETY: we wait below until every task has run, so the borrow outlives all uses.
    let fp: *const (dyn Fn(usize) + Sync) = unsafe { std::mem::transmute::<&(dyn Fn(usize) + Sync), &'static (dyn Fn(usize) + Sync)>(f) };
    let job = Arc::new(Job { f: fp, n, next: AtomicUsize::new(0), done: AtomicUsize::new(0), panicked: AtomicBool::new(false) });
    {
        let mut s = p.state.lock().unwrap();
        s.0 += 1;
        s.1 = Some(job.clone());
        p.generation.store(s.0, Ordering::Release);
    }
    p.cv.notify_all();
    IN_POOL.with(|c| c.set(true));
    work(&job);
    IN_POOL.with(|c| c.set(false));
    let mut spins = 0u32;
    while job.done.load(Ordering::Acquire) < n {
        spins += 1;
        if spins < 2000 {
            std::hint::spin_loop();
        } else {
            std::thread::yield_now();
        }
    }
    p.state.lock().unwrap().1 = None;
    if job.panicked.load(Ordering::Acquire) {
        panic!("AI worker task panicked");
    }
}

/// Splits `0..len` into about `parts` contiguous ranges and runs them in parallel.
pub fn ranges(len: usize, min_chunk: usize, f: &(dyn Fn(std::ops::Range<usize>) + Sync)) {
    if len == 0 {
        return;
    }
    let want = (threads() * 3).max(1);
    let chunk = len.div_ceil(want).max(min_chunk.max(1));
    let n = len.div_ceil(chunk);
    run(n, &|i| f(i * chunk..((i + 1) * chunk).min(len)));
}

/// A raw output pointer shared by tasks that write disjoint parts of one buffer.
#[derive(Clone, Copy)]
pub struct Out(pub *mut f32, pub usize);
unsafe impl Send for Out {}
unsafe impl Sync for Out {}

impl Out {
    pub fn new(v: &mut [f32]) -> Out {
        Out(v.as_mut_ptr(), v.len())
    }
    /// SAFETY: callers must make sure concurrent tasks use disjoint ranges.
    #[allow(clippy::mut_from_ref)]
    pub unsafe fn slice(&self, r: std::ops::Range<usize>) -> &mut [f32] {
        assert!(r.start <= r.end && r.end <= self.1);
        unsafe { std::slice::from_raw_parts_mut(self.0.add(r.start), r.end - r.start) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runs_every_task_once() {
        let hits: Vec<AtomicUsize> = (0..1000).map(|_| AtomicUsize::new(0)).collect();
        for _ in 0..20 {
            run(hits.len(), &|i| {
                hits[i].fetch_add(1, Ordering::Relaxed);
            });
        }
        assert!(hits.iter().all(|h| h.load(Ordering::Relaxed) == 20));
        let total = AtomicUsize::new(0);
        ranges(12345, 7, &|r| {
            total.fetch_add(r.len(), Ordering::Relaxed);
        });
        assert_eq!(total.load(Ordering::Relaxed), 12345);
    }
}
