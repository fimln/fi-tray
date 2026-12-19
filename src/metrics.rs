use std::time::Instant;

use windows::Win32::Foundation::FILETIME;
use windows::Win32::NetworkManagement::IpHelper::{FreeMibTable, GetIfTable2, MIB_IF_ROW2, MIB_IF_TABLE2};
use windows::Win32::NetworkManagement::Ndis::IfOperStatusUp;
use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows::Win32::System::Threading::GetSystemTimes;

const IF_TYPE_LOOPBACK: u32 = 24;
const MAX_RATE_INTERVAL_SECS: f64 = 35.0;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Snapshot {
    pub cpu_percent: f32,
    pub ram_percent: f32,
    pub rx_bytes_per_sec: u64,
    pub tx_bytes_per_sec: u64,
}

impl Snapshot {
    pub fn cpu_text(self) -> String {
        format!("{}%", self.cpu_percent.round().clamp(0.0, 100.0) as u32)
    }

    pub fn ram_text(self) -> String {
        format!("{}%", self.ram_percent.round().clamp(0.0, 100.0) as u32)
    }

    pub fn rx_text(self) -> String {
        format_bits_rate(self.rx_bytes_per_sec)
    }

    pub fn tx_text(self) -> String {
        format_bits_rate(self.tx_bytes_per_sec)
    }

    pub fn tooltip(self, is_english: bool, is_no_sleep: bool) -> String {
        let mut text = if is_english {
            format!(
                "fi-tray\nCPU: {} | RAM: {}\nDown: {} | Up: {}",
                self.cpu_text(),
                self.ram_text(),
                self.rx_text(),
                self.tx_text()
            )
        } else {
            format!(
                "fi-tray\nCPU: {} | RAM: {}\nUnduh: {} | Unggah: {}",
                self.cpu_text(),
                self.ram_text(),
                self.rx_text(),
                self.tx_text()
            )
        };
        if is_no_sleep {
            text.push_str(if is_english {
                "\nNo-Sleep: On"
            } else {
                "\nNo-Sleep: Aktif"
            });
        }
        text
    }
}

pub struct MetricsSampler {
    prev_cpu: Option<(u64, u64, u64)>,
    prev_net: Vec<(u64, u64, u64)>,
    next_net: Vec<(u64, u64, u64)>,
    last_net: Option<Instant>,
}

impl MetricsSampler {
    pub fn new() -> Self {
        let mut sampler = Self {
            prev_cpu: None,
            prev_net: Vec::new(),
            next_net: Vec::new(),
            last_net: None,
        };
        let _ = sampler.sample();
        sampler
    }

    pub fn sample(&mut self) -> Snapshot {
        let cpu_percent = self.sample_cpu();
        let ram_percent = sample_ram();
        let (rx_bytes_per_sec, tx_bytes_per_sec) = self.sample_network();
        Snapshot {
            cpu_percent,
            ram_percent,
            rx_bytes_per_sec,
            tx_bytes_per_sec,
        }
    }

    fn sample_cpu(&mut self) -> f32 {
        let (mut idle, mut kernel, mut user) = (FILETIME::default(), FILETIME::default(), FILETIME::default());
        // SAFETY: All three FILETIME pointers are valid writable stack locals.
        if unsafe { GetSystemTimes(Some(&mut idle), Some(&mut kernel), Some(&mut user)) }.is_err() {
            return 0.0;
        }
        let now = (ft_to_u64(idle), ft_to_u64(kernel), ft_to_u64(user));
        let pct = match self.prev_cpu {
            Some((p_idle, p_kernel, p_user)) => {
                let d_idle = now.0.saturating_sub(p_idle);
                let d_kernel = now.1.saturating_sub(p_kernel);
                let d_user = now.2.saturating_sub(p_user);
                // Windows kernel time includes idle time.
                let total = d_kernel.saturating_add(d_user);
                if total == 0 {
                    0.0
                } else {
                    let busy = total.saturating_sub(d_idle);
                    ((busy as f64 / total as f64) * 100.0).clamp(0.0, 100.0) as f32
                }
            }
            None => 0.0,
        };
        self.prev_cpu = Some(now);
        pct
    }

    fn sample_network(&mut self) -> (u64, u64) {
        let now = Instant::now();
        let secs = self
            .last_net
            .map(|t| now.saturating_duration_since(t).as_secs_f64())
            .filter(|&s| s > 0.0 && s <= MAX_RATE_INTERVAL_SECS);
        self.last_net = Some(now);

        let mut table: *mut MIB_IF_TABLE2 = std::ptr::null_mut();
        // SAFETY: GetIfTable2 allocates a MIB_IF_TABLE2 released below via FreeMibTable.
        if unsafe { GetIfTable2(&mut table) }.is_err() || table.is_null() {
            return (0, 0);
        }
        // SAFETY: GetIfTable2 succeeded with a non-null table containing NumEntries rows.
        let rows = unsafe { std::slice::from_raw_parts((*table).Table.as_ptr(), (*table).NumEntries as usize) };

        let mut total_rx = 0u64;
        let mut total_tx = 0u64;
        self.next_net.clear();

        for row in rows {
            if !is_wanted_interface(row) {
                continue;
            }
            // SAFETY: NET_LUID_LH union Value field is always valid for reading the 64-bit LUID.
            let luid = unsafe { row.InterfaceLuid.Value };
            if let (Some(&(_, p_in, p_out)), Some(s)) = (self.prev_net.iter().find(|&&(id, _, _)| id == luid), secs) {
                let rx = (row.InOctets.saturating_sub(p_in) as f64 / s) as u64;
                let tx = (row.OutOctets.saturating_sub(p_out) as f64 / s) as u64;
                total_rx = total_rx.saturating_add(rx);
                total_tx = total_tx.saturating_add(tx);
            }
            self.next_net.push((luid, row.InOctets, row.OutOctets));
        }

        // SAFETY: `table` was allocated by GetIfTable2 and is no longer referenced.
        unsafe { FreeMibTable(table.cast()) };
        std::mem::swap(&mut self.prev_net, &mut self.next_net);
        (total_rx, total_tx)
    }
}

fn sample_ram() -> f32 {
    let mut status = MEMORYSTATUSEX {
        dwLength: size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    // SAFETY: `status` has dwLength initialized to its struct size.
    if unsafe { GlobalMemoryStatusEx(&mut status) }.is_err() || status.ullTotalPhys == 0 {
        return 0.0;
    }
    let used = status.ullTotalPhys.saturating_sub(status.ullAvailPhys);
    ((used as f64 / status.ullTotalPhys as f64) * 100.0).clamp(0.0, 100.0) as f32
}

fn is_wanted_interface(row: &MIB_IF_ROW2) -> bool {
    let flags = row.InterfaceAndOperStatusFlags._bitfield;
    let is_hardware = flags & 0x01 != 0;
    let is_filter = flags & 0x02 != 0;
    if is_filter || row.Type == IF_TYPE_LOOPBACK || row.OperStatus != IfOperStatusUp {
        return false;
    }
    is_hardware || row.InOctets.saturating_add(row.OutOctets) > 0
}

fn ft_to_u64(ft: FILETIME) -> u64 {
    ((ft.dwHighDateTime as u64) << 32) | (ft.dwLowDateTime as u64)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RateKey {
    unit: u8,
    is_whole: bool,
    value: u64,
}

pub fn rate_key(bytes_per_sec: u64) -> RateKey {
    let bits = bytes_per_sec.saturating_mul(8);
    if bits >= 1_000_000_000 {
        scaled_key(bits, 1_000_000_000, 3)
    } else if bits >= 1_000_000 {
        scaled_key(bits, 1_000_000, 2)
    } else if bits >= 1_000 {
        scaled_key(bits, 1_000, 1)
    } else {
        RateKey {
            unit: 0,
            is_whole: true,
            value: bits,
        }
    }
}

fn scaled_key(bits: u64, unit_scale: u64, unit: u8) -> RateKey {
    let scale = u128::from(unit_scale);
    let bits = u128::from(bits);
    let tenths = (bits * 10 + scale / 2) / scale;
    if tenths >= 1000 {
        let whole = (bits + scale / 2) / scale;
        RateKey {
            unit,
            is_whole: true,
            value: whole as u64,
        }
    } else {
        RateKey {
            unit,
            is_whole: false,
            value: tenths as u64,
        }
    }
}

pub fn format_bits_rate(bytes_per_sec: u64) -> String {
    let key = rate_key(bytes_per_sec);
    let unit = match key.unit {
        3 => "Gbps",
        2 => "Mbps",
        1 => "Kbps",
        _ => "bps",
    };
    if key.is_whole {
        format!("{} {unit}", key.value)
    } else {
        format!("{},{} {unit}", key.value / 10, key.value % 10)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_network_rates_in_bits_per_second() {
        assert_eq!(format_bits_rate(0), "0 bps");
        assert_eq!(format_bits_rate(125), "1,0 Kbps");
        assert_eq!(format_bits_rate(15_000), "120 Kbps");
        assert_eq!(format_bits_rate(362_500), "2,9 Mbps");
        assert_eq!(format_bits_rate(11_850_000), "94,8 Mbps");
        assert_eq!(format_bits_rate(12_500_000), "100 Mbps");
        assert_eq!(format_bits_rate(125_000_000), "1,0 Gbps");
    }

    #[test]
    fn snapshot_formats_percentages() {
        let snap = Snapshot {
            cpu_percent: 4.7,
            ram_percent: 50.2,
            rx_bytes_per_sec: 11_850_000,
            tx_bytes_per_sec: 362_500,
        };
        assert_eq!(snap.cpu_text(), "5%");
        assert_eq!(snap.ram_text(), "50%");
        assert_eq!(snap.rx_text(), "94,8 Mbps");
        assert_eq!(snap.tx_text(), "2,9 Mbps");
    }

    #[test]
    fn tooltip_reflects_language_and_no_sleep() {
        let snap = Snapshot {
            cpu_percent: 12.0,
            ram_percent: 45.0,
            rx_bytes_per_sec: 125_000,
            tx_bytes_per_sec: 0,
        };
        assert_eq!(
            snap.tooltip(false, false),
            "fi-tray\nCPU: 12% | RAM: 45%\nUnduh: 1,0 Mbps | Unggah: 0 bps"
        );
        assert_eq!(
            snap.tooltip(false, true),
            "fi-tray\nCPU: 12% | RAM: 45%\nUnduh: 1,0 Mbps | Unggah: 0 bps\nNo-Sleep: Aktif"
        );
        assert_eq!(
            snap.tooltip(true, false),
            "fi-tray\nCPU: 12% | RAM: 45%\nDown: 1,0 Mbps | Up: 0 bps"
        );
        assert_eq!(
            snap.tooltip(true, true),
            "fi-tray\nCPU: 12% | RAM: 45%\nDown: 1,0 Mbps | Up: 0 bps\nNo-Sleep: On"
        );
    }
}
