//! Host-wide counters for the status bar's machine load on macOS and Windows. Linux reads
//! `/proc` in the server instead, so this sidecar does not advertise them there.
//!
//! The collector keeps each device's previous cumulative counters and answers with aggregate
//! deltas since its previous request, over its own monotonic clock, so a request queued behind a
//! process sample cannot skew the rates. Nothing here touches the process table.

use serde::Serialize;
use std::collections::HashMap;
use std::time::{Duration, Instant};

/// A delta over a longer gap than this is an average over idle time, not a reading.
const MAX_DELTA_AGE: Duration = Duration::from_secs(30);

pub const SUPPORTED: bool = cfg!(any(target_os = "macos", target_os = "windows"));

/// Two cumulative byte counters of one device: received/transmitted or read/written.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Pair(pub u64, pub u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CpuTicks {
    pub busy: u64,
    pub total: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Memory {
    pub total_bytes: u64,
    pub available_bytes: u64,
}

#[derive(Debug, Default)]
pub struct Reading {
    pub cpu: Option<CpuTicks>,
    pub memory: Option<Memory>,
    pub network: Option<HashMap<String, Pair>>,
    pub disks: Option<HashMap<String, Pair>>,
}

#[derive(Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Cpu {
    pub utilization: f64,
    pub cores: u32,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NetworkDelta {
    pub received_bytes: u64,
    pub transmitted_bytes: u64,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DiskDelta {
    pub read_bytes: u64,
    pub written_bytes: u64,
}

#[derive(Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Payload {
    /// False on the first request, or after a gap over `MAX_DELTA_AGE`: deltas are absent.
    pub primed: bool,
    pub elapsed_ms: u64,
    pub collection_duration_micros: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cpu: Option<Cpu>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub memory: Option<Memory>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub network: Option<NetworkDelta>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disk: Option<DiskDelta>,
}

/// Sums per-device deltas. A device on only one side, or whose counter went backwards (reset,
/// replaced), is skipped; with nothing comparable there is no reading.
pub fn sum_deltas(previous: &HashMap<String, Pair>, next: &HashMap<String, Pair>) -> Option<Pair> {
    let mut sum: Option<Pair> = None;
    for (key, now) in next {
        let Some(before) = previous.get(key) else {
            continue;
        };
        if now.0 < before.0 || now.1 < before.1 {
            continue;
        }
        let total = sum.get_or_insert_default();
        total.0 = total.0.saturating_add(now.0 - before.0);
        total.1 = total.1.saturating_add(now.1 - before.1);
    }
    sum
}

pub fn cpu_between(before: Option<CpuTicks>, after: Option<CpuTicks>, cores: u32) -> Option<Cpu> {
    let (before, after) = (before?, after?);
    if after.total <= before.total || after.busy < before.busy {
        return None;
    }
    let busy = (after.busy - before.busy) as f64;
    let total = (after.total - before.total) as f64;
    Some(Cpu {
        utilization: (busy / total).clamp(0.0, 1.0),
        cores: cores.max(1),
    })
}

pub fn payload(
    previous: Option<(Instant, &Reading)>,
    next: &Reading,
    now: Instant,
    collection: Duration,
    cores: u32,
) -> Payload {
    let base = Payload {
        primed: false,
        elapsed_ms: 0,
        collection_duration_micros: collection.as_micros().min(u64::MAX as u128) as u64,
        cpu: None,
        memory: next.memory,
        network: None,
        disk: None,
    };
    let Some((at, before)) = previous else {
        return base;
    };
    let elapsed = now.saturating_duration_since(at);
    if elapsed.is_zero() || elapsed > MAX_DELTA_AGE {
        return base;
    }
    let pair = |before: &Option<HashMap<String, Pair>>, after: &Option<HashMap<String, Pair>>| {
        sum_deltas(before.as_ref()?, after.as_ref()?)
    };
    Payload {
        primed: true,
        elapsed_ms: elapsed.as_millis().min(u64::MAX as u128) as u64,
        cpu: cpu_between(before.cpu, next.cpu, cores),
        network: pair(&before.network, &next.network).map(|delta| NetworkDelta {
            received_bytes: delta.0,
            transmitted_bytes: delta.1,
        }),
        disk: pair(&before.disks, &next.disks).map(|delta| DiskDelta {
            read_bytes: delta.0,
            written_bytes: delta.1,
        }),
        ..base
    }
}

pub struct HostCollector {
    previous: Option<(Instant, Reading)>,
    cores: u32,
    platform: platform::State,
}

impl HostCollector {
    pub fn new() -> Self {
        Self {
            previous: None,
            cores: std::thread::available_parallelism()
                .map(|cores| cores.get() as u32)
                .unwrap_or(1),
            platform: platform::State::new(),
        }
    }

    pub fn collect(&mut self) -> Payload {
        let started = Instant::now();
        let reading = self.platform.read();
        let now = Instant::now();
        let payload = payload(
            self.previous.as_ref().map(|(at, reading)| (*at, reading)),
            &reading,
            now,
            now - started,
            self.cores,
        );
        self.previous = Some((now, reading));
        payload
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use super::{CpuTicks, Memory, Pair, Reading};
    use std::collections::HashMap;
    use std::ffi::{c_char, c_void};
    use std::time::{Duration, Instant};

    /// Disks come and go rarely; listing the drivers (and their parent devices) is the costly
    /// part of a read, so it happens at most this often and each request reads statistics only.
    const DRIVER_RELIST: Duration = Duration::from_secs(60);

    unsafe extern "C" {
        fn noli_host_cpu_ticks(busy: *mut u64, total: *mut u64) -> i32;
        fn noli_host_memory(total: *mut u64, available: *mut u64) -> i32;
        fn noli_block_storage_drivers(
            context: *mut c_void,
            visit: extern "C" fn(*mut c_void, u32, u64),
        ) -> i32;
        fn noli_block_storage_read(driver: u32, read: *mut u64, written: *mut u64) -> i32;
        fn noli_release_entry(entry: u32);
        fn noli_network_stats(
            context: *mut c_void,
            visit: extern "C" fn(*mut c_void, *const c_char, usize, u64, u64),
        ) -> i32;
    }

    /// A storage driver's registry entry, held between reads and released on drop.
    struct Driver {
        entry: u32,
        id: String,
    }

    impl Drop for Driver {
        fn drop(&mut self) {
            unsafe { noli_release_entry(self.entry) };
        }
    }

    extern "C" fn visit_driver(context: *mut c_void, entry: u32, id: u64) {
        // The C function calls back synchronously with the list passed by list_drivers().
        let drivers = unsafe { &mut *context.cast::<Vec<Driver>>() };
        drivers.push(Driver {
            entry,
            id: id.to_string(),
        });
    }

    // Wi-Fi and Ethernet; utun, awdl, bridges and loopback carry traffic counted on en* too.
    extern "C" fn visit_interface(
        context: *mut c_void,
        name: *const c_char,
        length: usize,
        received: u64,
        transmitted: u64,
    ) {
        // The C function calls back synchronously with the map passed by network().
        let interfaces = unsafe { &mut *context.cast::<HashMap<String, Pair>>() };
        let name = unsafe { std::slice::from_raw_parts(name.cast::<u8>(), length) };
        if name.starts_with(b"en") {
            interfaces.insert(
                String::from_utf8_lossy(name).into_owned(),
                Pair(received, transmitted),
            );
        }
    }

    pub struct State {
        drivers: Vec<Driver>,
        listed_at: Option<Instant>,
    }

    impl State {
        pub fn new() -> Self {
            Self {
                drivers: Vec::new(),
                listed_at: None,
            }
        }

        pub fn read(&mut self) -> Reading {
            if self
                .listed_at
                .is_none_or(|at| at.elapsed() >= DRIVER_RELIST)
            {
                self.drivers = list_drivers();
                self.listed_at = Some(Instant::now());
            }
            Reading {
                cpu: cpu(),
                memory: memory(),
                network: network(),
                disks: Some(
                    self.drivers
                        .iter()
                        // A disk that went away fails its read and is skipped until the relist.
                        .filter_map(|driver| {
                            let (mut read, mut written) = (0, 0);
                            (unsafe {
                                noli_block_storage_read(driver.entry, &mut read, &mut written)
                            } == 0)
                                .then(|| (driver.id.clone(), Pair(read, written)))
                        })
                        .collect(),
                ),
            }
        }
    }

    fn list_drivers() -> Vec<Driver> {
        let mut drivers = Vec::new();
        unsafe { noli_block_storage_drivers((&raw mut drivers).cast(), visit_driver) };
        drivers
    }

    fn network() -> Option<HashMap<String, Pair>> {
        let mut interfaces = HashMap::new();
        (unsafe { noli_network_stats((&raw mut interfaces).cast(), visit_interface) } == 0)
            .then_some(interfaces)
    }

    fn cpu() -> Option<CpuTicks> {
        let (mut busy, mut total) = (0, 0);
        (unsafe { noli_host_cpu_ticks(&mut busy, &mut total) } == 0)
            .then_some(CpuTicks { busy, total })
    }

    fn memory() -> Option<Memory> {
        let (mut total_bytes, mut available_bytes) = (0, 0);
        (unsafe { noli_host_memory(&mut total_bytes, &mut available_bytes) } == 0).then_some(
            Memory {
                total_bytes,
                available_bytes: available_bytes.min(total_bytes),
            },
        )
    }
}

#[cfg(target_os = "windows")]
mod platform {
    use super::{CpuTicks, Memory, Pair, Reading};
    use std::collections::HashMap;
    use std::time::{Duration, Instant};
    use windows::Win32::Foundation::{CloseHandle, FILETIME, HANDLE};
    use windows::Win32::NetworkManagement::IpHelper::{FreeMibTable, GetIfTable2, MIB_IF_TABLE2};
    use windows::Win32::NetworkManagement::Ndis::MediaConnectStateConnected;
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE,
        FindFirstVolumeW, FindNextVolumeW, FindVolumeClose, GetDriveTypeW, OPEN_EXISTING,
    };
    use windows::Win32::System::IO::DeviceIoControl;
    use windows::Win32::System::Ioctl::{
        DISK_PERFORMANCE, IOCTL_DISK_PERFORMANCE, IOCTL_DISK_PERFORMANCE_OFF,
    };
    use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    use windows::Win32::System::Threading::GetSystemTimes;
    use windows::core::PCWSTR;

    const DRIVE_FIXED: u32 = 3;
    const VOLUME_RELIST: Duration = Duration::from_secs(60);
    // MIB_IF_ROW2.InterfaceAndOperStatusFlags bits.
    const HARDWARE_INTERFACE: u8 = 1 << 0;
    const FILTER_INTERFACE: u8 = 1 << 1;

    /// A fixed volume's open handle. Every IOCTL_DISK_PERFORMANCE takes a reference on the
    /// volume's performance counters, so the first read keeps one (the counters stay on, and
    /// cumulative, while the collector lives) and every later read is balanced at once with
    /// IOCTL_DISK_PERFORMANCE_OFF. Dropping the volume releases the kept reference.
    struct Volume {
        handle: HANDLE,
        holds_counters: bool,
    }

    impl Volume {
        fn open(path: &str) -> Option<Self> {
            let path = wide(path);
            // Zero access rights: enough for the performance IOCTLs, and needs no elevation.
            let handle = unsafe {
                CreateFileW(
                    PCWSTR(path.as_ptr()),
                    0,
                    FILE_SHARE_READ | FILE_SHARE_WRITE,
                    None,
                    OPEN_EXISTING,
                    FILE_FLAGS_AND_ATTRIBUTES(0),
                    None,
                )
            }
            .ok()?;
            Some(Self {
                handle,
                holds_counters: false,
            })
        }

        /// None when the query fails, so the volume is skipped rather than repeating old counters.
        fn read(&mut self) -> Option<Pair> {
            let mut performance = DISK_PERFORMANCE::default();
            let mut returned = 0u32;
            unsafe {
                DeviceIoControl(
                    self.handle,
                    IOCTL_DISK_PERFORMANCE,
                    None,
                    0,
                    Some((&raw mut performance).cast()),
                    size_of::<DISK_PERFORMANCE>() as u32,
                    Some(&mut returned),
                    None,
                )
            }
            .ok()?;
            if self.holds_counters {
                self.release();
            } else {
                self.holds_counters = true;
            }
            Some(Pair(
                u64::try_from(performance.BytesRead).ok()?,
                u64::try_from(performance.BytesWritten).ok()?,
            ))
        }

        fn release(&self) {
            // A synchronous DeviceIoControl needs lpBytesReturned even when nothing is returned.
            let mut returned = 0u32;
            let _ = unsafe {
                DeviceIoControl(
                    self.handle,
                    IOCTL_DISK_PERFORMANCE_OFF,
                    None,
                    0,
                    None,
                    0,
                    Some(&mut returned),
                    None,
                )
            };
        }
    }

    impl Drop for Volume {
        fn drop(&mut self) {
            if self.holds_counters {
                self.release();
            }
            let _ = unsafe { CloseHandle(self.handle) };
        }
    }

    pub struct State {
        /// Fixed volumes by GUID path (`\\?\Volume{…}`): one entry per volume, however many
        /// drive letters or folders mount it.
        volumes: HashMap<String, Volume>,
        listed_at: Option<Instant>,
    }

    impl State {
        pub fn new() -> Self {
            Self {
                volumes: HashMap::new(),
                listed_at: None,
            }
        }

        pub fn read(&mut self) -> Reading {
            if self
                .listed_at
                .is_none_or(|at| at.elapsed() >= VOLUME_RELIST)
            {
                let listed = fixed_volumes();
                // Volumes that went away release their counters as they drop.
                self.volumes.retain(|path, _| listed.contains(path));
                for path in listed {
                    if !self.volumes.contains_key(&path)
                        && let Some(volume) = Volume::open(&path)
                    {
                        self.volumes.insert(path, volume);
                    }
                }
                self.listed_at = Some(Instant::now());
            }
            Reading {
                cpu: cpu(),
                memory: memory(),
                network: network(),
                disks: Some(
                    self.volumes
                        .iter_mut()
                        .filter_map(|(path, volume)| Some((path.clone(), volume.read()?)))
                        .collect(),
                ),
            }
        }
    }

    fn ticks(time: FILETIME) -> u64 {
        (u64::from(time.dwHighDateTime) << 32) | u64::from(time.dwLowDateTime)
    }

    // Not sysinfo's PDH path, which reports 0% when the performance counters are broken.
    fn cpu() -> Option<CpuTicks> {
        let (mut idle, mut kernel, mut user) = (
            FILETIME::default(),
            FILETIME::default(),
            FILETIME::default(),
        );
        unsafe { GetSystemTimes(Some(&mut idle), Some(&mut kernel), Some(&mut user)) }.ok()?;
        // Kernel time includes idle time.
        let total = ticks(kernel).saturating_add(ticks(user));
        Some(CpuTicks {
            busy: total.saturating_sub(ticks(idle)),
            total,
        })
    }

    fn memory() -> Option<Memory> {
        let mut status = MEMORYSTATUSEX {
            dwLength: size_of::<MEMORYSTATUSEX>() as u32,
            ..Default::default()
        };
        unsafe { GlobalMemoryStatusEx(&mut status) }.ok()?;
        Some(Memory {
            total_bytes: status.ullTotalPhys,
            available_bytes: status.ullAvailPhys.min(status.ullTotalPhys),
        })
    }

    // Hardware interfaces only: Hyper-V and WSL vEthernet adapters, and filter drivers stacked on
    // a NIC, would count the same traffic again.
    fn network() -> Option<HashMap<String, Pair>> {
        let mut table: *mut MIB_IF_TABLE2 = std::ptr::null_mut();
        if unsafe { GetIfTable2(&mut table) }.is_err() || table.is_null() {
            return None;
        }
        let mut interfaces = HashMap::new();
        // SAFETY: GetIfTable2 succeeded, so `table` holds NumEntries rows until FreeMibTable.
        unsafe {
            let rows =
                std::slice::from_raw_parts((*table).Table.as_ptr(), (*table).NumEntries as usize);
            for row in rows {
                let flags = row.InterfaceAndOperStatusFlags._bitfield;
                if flags & HARDWARE_INTERFACE == 0
                    || flags & FILTER_INTERFACE != 0
                    || row.MediaConnectState != MediaConnectStateConnected
                {
                    continue;
                }
                interfaces.insert(
                    row.InterfaceLuid.Value.to_string(),
                    Pair(row.InOctets, row.OutOctets),
                );
            }
            FreeMibTable(table.cast());
        }
        Some(interfaces)
    }

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn fixed_volumes() -> Vec<String> {
        let mut volumes = Vec::new();
        let mut name = [0u16; 260];
        let Ok(find) = (unsafe { FindFirstVolumeW(&mut name) }) else {
            return volumes;
        };
        loop {
            let length = name.iter().position(|&c| c == 0).unwrap_or(name.len());
            let root = String::from_utf16_lossy(&name[..length]);
            let path = wide(&root);
            if unsafe { GetDriveTypeW(PCWSTR(path.as_ptr())) } == DRIVE_FIXED {
                // The volume device is the GUID path without its trailing backslash.
                volumes.push(root.trim_end_matches('\\').to_owned());
            }
            if unsafe { FindNextVolumeW(find, &mut name) }.is_err() {
                break;
            }
        }
        let _ = unsafe { FindVolumeClose(find) };
        volumes
    }
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
mod platform {
    use super::Reading;

    pub struct State;

    impl State {
        pub fn new() -> Self {
            Self
        }

        pub fn read(&mut self) -> Reading {
            Reading::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn devices(rows: &[(&str, u64, u64)]) -> HashMap<String, Pair> {
        rows.iter()
            .map(|(name, a, b)| ((*name).to_owned(), Pair(*a, *b)))
            .collect()
    }

    #[test]
    fn sums_deltas_of_devices_present_on_both_sides() {
        let before = devices(&[("a", 100, 10), ("b", 50, 5), ("gone", 1, 1)]);
        let after = devices(&[("a", 160, 12), ("b", 70, 5), ("new", 900, 900)]);
        assert_eq!(sum_deltas(&before, &after), Some(Pair(80, 2)));
    }

    #[test]
    fn skips_a_device_whose_counters_went_backwards() {
        let before = devices(&[("a", 100, 10), ("b", 50, 5)]);
        let after = devices(&[("a", 5, 12), ("b", 60, 6)]);
        assert_eq!(sum_deltas(&before, &after), Some(Pair(10, 1)));
    }

    #[test]
    fn has_no_reading_without_a_comparable_device() {
        let before = devices(&[("a", 100, 10)]);
        let after = devices(&[("b", 100, 10)]);
        assert_eq!(sum_deltas(&before, &after), None);
    }

    #[test]
    fn cpu_utilization_is_busy_over_total_ticks() {
        let cpu = cpu_between(
            Some(CpuTicks {
                busy: 100,
                total: 1_000,
            }),
            Some(CpuTicks {
                busy: 400,
                total: 2_000,
            }),
            8,
        );
        assert_eq!(
            cpu,
            Some(Cpu {
                utilization: 0.3,
                cores: 8
            })
        );
        assert_eq!(
            cpu_between(
                Some(CpuTicks { busy: 1, total: 10 }),
                Some(CpuTicks { busy: 1, total: 10 }),
                8
            ),
            None
        );
    }

    fn reading(network: &[(&str, u64, u64)]) -> Reading {
        Reading {
            cpu: None,
            memory: Some(Memory {
                total_bytes: 8,
                available_bytes: 4,
            }),
            network: Some(devices(network)),
            disks: None,
        }
    }

    #[test]
    fn the_first_request_and_a_long_gap_are_unprimed() {
        let start = Instant::now();
        let first = reading(&[("en0", 0, 0)]);
        let unprimed = payload(None, &first, start, Duration::ZERO, 4);
        assert!(!unprimed.primed);
        assert_eq!(unprimed.network, None);
        assert_eq!(unprimed.memory, first.memory);

        let later = reading(&[("en0", 10, 10)]);
        let stale = payload(
            Some((start, &first)),
            &later,
            start + MAX_DELTA_AGE + Duration::from_millis(1),
            Duration::ZERO,
            4,
        );
        assert!(!stale.primed);

        let fresh = payload(
            Some((start, &first)),
            &later,
            start + Duration::from_secs(2),
            Duration::ZERO,
            4,
        );
        assert!(fresh.primed);
        assert_eq!(fresh.elapsed_ms, 2_000);
        assert_eq!(
            fresh.network,
            Some(NetworkDelta {
                received_bytes: 10,
                transmitted_bytes: 10
            })
        );
        assert_eq!(fresh.disk, None);
    }
}
