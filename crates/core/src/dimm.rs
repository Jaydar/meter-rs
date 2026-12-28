//! SMBIOS Type 17：仅启动时读取已安装的内存条，速率单位为 MT/s。
use windows::Win32::System::SystemInformation::{GetSystemFirmwareTable, RSMB};

pub struct DimmEntry {
    pub id: String,
    pub name: String,
    pub capacity: i32,
    pub speed: i32,
    pub maximum: i32,
    pub generation: i32,
}

pub fn enumerate() -> Vec<DimmEntry> {
    let size = unsafe { GetSystemFirmwareTable(RSMB, 0, None) } as usize;
    let mut data = vec![0; size];
    if size < 8 || unsafe { GetSystemFirmwareTable(RSMB, 0, Some(&mut data)) } as usize != size {
        return Vec::new();
    }
    parse(&data[8..])
}

fn parse(mut data: &[u8]) -> Vec<DimmEntry> {
    let mut modules = Vec::new();
    while data.len() >= 4 && data[0] != 127 {
        let len = data[1] as usize;
        if len < 4 || len > data.len() { break; }
        let (record, tail) = data.split_at(len);
        let Some(end) = tail.windows(2).position(|w| w == [0, 0]) else { break };
        data = &tail[end + 2..];
        if record[0] != 17 || len < 0x15 { continue; }
        let word = |offset: usize| record.get(offset..offset + 2)
            .map_or(0, |b| u16::from_le_bytes([b[0], b[1]]));
        let extended = |offset: usize| record.get(offset..offset + 4)
            .map_or(0, |b| i32::from_le_bytes(b.try_into().unwrap()) & i32::MAX);
        let speed = |offset, ext| match word(offset) {
            0xffff => extended(ext),
            value => value as i32,
        };
        let mb = match word(0x0c) {
            0 => continue,
            0xffff => 0,
            0x7fff => extended(0x1c),
            n if n & 0x8000 != 0 => (n & 0x7fff) as i32 / 1024,
            n => n as i32,
        };
        let string = |index: u8| tail[..end].split(|&b| b == 0).nth(index.wrapping_sub(1) as usize)
            .and_then(|s| std::str::from_utf8(s).ok()).unwrap_or("").trim();
        let slot = format!("{} {}", string(record[17]), string(record[16]));
        let model = record.get(0x1a).map_or("", |&index| string(index));
        let maker = record.get(0x17).map_or("", |&index| string(index));
        let fallback = match model.to_ascii_lowercase().as_str() {
            "" | "unknown" | "none" | "not specified" | "default string" | "partnum" => slot.trim().trim_start_matches("P0 CHANNEL "),
            _ => model,
        };
        let name = match maker.to_ascii_lowercase().as_str() {
            s if s.contains("hynix") => "SK hynix",
            s if s.starts_with("micron") => "Micron",
            s if s.starts_with("crucial") => "Crucial",
            s if s.starts_with("samsung") => "Samsung",
            s if s.starts_with("kingston") => "Kingston",
            s if s.starts_with("corsair") => "Corsair",
            s if s.starts_with("adata") => "ADATA",
            s if s.starts_with("g.skill") => "G.SKILL",
            "" | "unknown" | "none" | "not specified" | "default string" | "manufacturer" => {
                if model.starts_with("CT") && model.as_bytes().get(2).is_some_and(u8::is_ascii_digit) && model.contains('G') {
                    "Crucial"
                } else { fallback }
            }
            _ => maker,
        };
        let handle = word(2);
        modules.push(DimmEntry {
            id: format!("dimm-{handle:04x}"),
            name: if name.is_empty() { format!("DIMM #{handle}") } else { name.into() },
            capacity: mb, speed: speed(0x20, 0x58), maximum: speed(0x15, 0x54),
            generation: record[0x12] as i32,
        });
    }
    modules
}

#[cfg(test)]
#[test]
fn installed_slots_only() {
    let mut table = vec![17, 21];
    table.resize(23, 0);
    let mut slot = vec![0; 34];
    slot[..4].copy_from_slice(&[17, 34, 3, 0]);
    slot[12..14].copy_from_slice(&0x7fffu16.to_le_bytes());
    slot[28..32].copy_from_slice(&32768u32.to_le_bytes());
    slot[21..23].copy_from_slice(&5600u16.to_le_bytes());
    slot[32..34].copy_from_slice(&5200u16.to_le_bytes());
    slot[16] = 1;
    slot[0x17] = 3;
    slot[0x1a] = 2;
    table.extend(&slot);
    table.extend(b"DIMM 0\0CT32G52C42S5.M16GB  \0Unknown\0\0");
    slot[2] = 4;
    table.extend(slot);
    table.extend(b"DIMM 1\0MTC8C1084S1SC56BD1 KF\0Micron Technology");
    table.extend([0, 0, 17, 64, 0, 0]);
    let modules = parse(&table);
    assert_eq!(modules.len(), 2);
    assert_eq!(modules[0].name, "Crucial");
    assert_eq!(modules[1].name, "Micron");
    assert_eq!((modules[0].capacity, modules[0].speed, modules[0].maximum), (32768, 5200, 5600));
}
