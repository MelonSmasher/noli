//! PERFORMANCE.md section 4, issue #368: starting a host command never copies
//! this process's address space. `std` forks for a program it has to search a
//! changed `PATH` for. A fork copies the page tables and write-protects every
//! page, so the next write to each page faults; with a 3 GB server heap that
//! stalled every thread, including the one reading OMP's output, for as long
//! as commands kept starting.
//!
//! The test runs in its own process: the fault count is process-wide.
#![cfg(target_os = "linux")]
#![allow(clippy::unwrap_used)]

use noli_host::{Exec, Host, Spawn};

const HEAP: usize = 256 << 20;
const PAGE: usize = 4096;

/// Minor page faults of this process so far: `minflt` in proc(5).
fn minor_faults() -> u64 {
    let stat = std::fs::read_to_string("/proc/self/stat").unwrap();
    // The command name may contain spaces; the fields after it do not.
    stat[stat.rfind(')').unwrap() + 2..].split(' ').nth(7).unwrap().parse().unwrap()
}

#[tokio::test]
async fn host_commands_start_without_forking_this_process() {
    let host = Host::local();
    // A bare name with `PATH` set is what made `std` fork.
    let env = vec![("PATH".to_owned(), std::env::var("PATH").unwrap())];
    let spawn = || Spawn { program: "true".into(), args: Vec::new(), cwd: Some("/".into()), env: env.clone() };
    let mut heap = vec![1_u8; HEAP];
    // Capture the login environment and settle the allocator first.
    host.exec(Exec::new("true", Vec::<String>::new())).await.unwrap();
    heap.chunks_mut(PAGE).for_each(|page| page[0] = 2);

    // After a fork every page of `heap` faults on its next write: 65,536
    // faults here, 128 if the kernel copies whole 2 MiB pages. Without one,
    // starting all three commands was measured at one fault.
    let mut before = minor_faults();
    let mut started = |entry: &str| {
        heap.chunks_mut(PAGE).for_each(|page| page[0] = page[0].wrapping_add(1));
        let now = minor_faults();
        assert!(now - before < 64, "Host::{entry} took {} minor page faults; a fork takes up to {}", now - before, HEAP / PAGE);
        before = now;
    };
    let mut exec = Exec::new("true", Vec::<String>::new());
    exec.env = env.clone();
    exec.cwd = Some("/".into());
    assert_eq!(host.exec(exec).await.unwrap().code, Some(0));
    started("exec");
    assert!(host.spawn(spawn()).await.unwrap().wait().await.unwrap().success());
    started("spawn");
    assert!(host.spawn_group(spawn()).await.unwrap().child.wait().await.unwrap().success());
    started("spawn_group");
}
