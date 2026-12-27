//! Optional --scale probes for the offline desktop-smoke example.
use diskdelta::query;
use nsh_core::prelude::timer;
use rusqlite::Connection;
use std::{
    path::Path,
    sync::OnceLock,
    time::{Duration, Instant},
};

pub static START: OnceLock<Instant> = OnceLock::new();

pub fn enabled() -> bool {
    std::env::args_os().any(|s| s == "--scale")
}

/// Expand the first real replay result into a controlled series. Use distinct
/// runs and timestamps so history and interval queries have realistic indexes.
pub fn populate(db: &Connection) {
    db.execute_batch(
        "BEGIN;
         WITH RECURSIVE n(v) AS (VALUES(2) UNION ALL SELECT v+1 FROM n WHERE v<10000)
         INSERT INTO runs(id,at,trigger,scan,problem)
         SELECT v,at+1800*(v-1),'timer',scan,'' FROM runs,n WHERE id=1;
         INSERT INTO snapshots(id,run,disk,at,path,kind,raw,stderr,exit,reading,valid,rule,reason)
         SELECT r.id,r.id,disk,r.at,path,kind,raw,stderr,exit,reading,valid,rule,reason
         FROM snapshots s,runs r WHERE s.id=1 AND r.id>1;
         UPDATE slots SET last_snapshot=10000,verified_since=(SELECT max(at) FROM runs);
         UPDATE disks SET due=(SELECT max(at) FROM runs)+1800;
         COMMIT;",
    )
    .unwrap();
}

fn median(name: &str, mut query: impl FnMut()) {
    query();
    let mut samples = [Duration::ZERO; 11];
    for elapsed in &mut samples {
        let start = Instant::now();
        query();
        *elapsed = start.elapsed();
    }
    samples.sort_unstable();
    println!("{name}, median of 11: {:?}", samples[5]);
}

pub fn measure_queries(dir: &Path) {
    let db = query::open(dir, true).unwrap();
    median("overview and first 25", || {
        let overview = query::overview(&db).unwrap();
        let first = query::history(&db, Some(1), 0, 25).unwrap();
        assert_eq!(overview.disks[0].latest.id, 10000);
        assert_eq!((first[0].id, first[24].id), (10000, 9976));
    });
    median("last 25 by offset", || {
        let last = query::history(&db, Some(1), 9975, 25).unwrap();
        assert_eq!((last[0].id, last[24].id), (25, 1));
    });
    // The desktop seeks through the next ID and requests one extra row
    // to decide whether to enable its next-page button.
    median("last 25 by desktop seek", || {
        let last = query::history(&db, Some(1), query::PageStart::through(25), 26).unwrap();
        assert_eq!(last.len(), 25);
        assert_eq!((last[0].id, last[24].id), (25, 1));
    });
    median("compare 1 to 10000", || {
        let diff = query::compare(&db, 1, Some(1), Some(10000), false, false).unwrap();
        assert!(!diff.rows.is_empty());
    });
    assert!(db.is_autocommit());
}

pub async fn measure_idle((width, height): (f32, f32)) {
    let elapsed = START.get().unwrap().elapsed();
    println!("Native layout {width} x {height}, two frames after launch: {elapsed:?}");
    timer(Duration::from_secs(3)).await;
    #[cfg(windows)]
    let before = sample();
    let start = Instant::now();
    timer(Duration::from_secs(60)).await;
    let elapsed = start.elapsed();
    #[cfg(windows)]
    {
        let after = sample();
        let cpu = (after.0 - before.0) as f64 / 10_000_000.;
        println!(
            "Process CPU {cpu:.6} s, {:.3}% of one core, working set {:.2} -> {:.2} MiB, lifetime peak {:.2} MiB",
            cpu * 100. / elapsed.as_secs_f64(),
            before.1,
            after.1,
            after.2,
        );
    }
    println!("Idle sample complete: {elapsed:?}");
}

#[cfg(windows)]
fn sample() -> (u64, f64, f64) {
    use windows_sys::Win32::{
        Foundation::FILETIME,
        System::{
            ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS},
            Threading::{GetCurrentProcess, GetProcessTimes},
        },
    };
    let mut created = FILETIME::default();
    let mut exited = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    let mut memory = PROCESS_MEMORY_COUNTERS::default();
    let bytes = size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
    // SAFETY: The pseudo handle denotes this window process. Each output points
    // to distinct, live stack storage of exactly the requested type and size.
    unsafe {
        let process = GetCurrentProcess();
        assert_ne!(
            GetProcessTimes(process, &mut created, &mut exited, &mut kernel, &mut user),
            0
        );
        assert_ne!(K32GetProcessMemoryInfo(process, &mut memory, bytes), 0);
    }
    let ticks = |t: FILETIME| (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime);
    (
        ticks(kernel) + ticks(user),
        memory.WorkingSetSize as f64 / 1048576.,
        memory.PeakWorkingSetSize as f64 / 1048576.,
    )
}
