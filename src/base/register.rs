//! LiteMonitor 的 SensorMatcher 映射 CPU.Temp，寄存器来自 LibreHardwareMonitorLib
//! v0.9.6 的 Hardware/Cpu/{IntelCpu,Amd17Cpu,Amd10Cpu}.cs。

/// Intel MSR：默认温度 = TjMax - 温差。
pub mod intel {
    pub const MSR_RAPL_POWER_UNIT: u32 = 0x606;
    pub const MSR_PKG_ENERGY_STATUS: u32 = 0x611;
    /// TjMax 在 [23:16]，部分旧处理器按型号确定。
    pub const IA32_TEMPERATURE_TARGET: u32 = 0x01A2;
    /// 每个物理核心的温差 [22:16]，位 31 为有效标志。
    pub const IA32_THERM_STATUS: u32 = 0x019C;
    /// CPU Package 的温差 [22:16]，不是各核心温度的平均值。
    pub const IA32_PACKAGE_THERM_STATUS: u32 = 0x01B1;
}

/// AMD Zen 的 SMN 地址，按 Amd17Cpu 中的 CPUID Model 选择 CCD 首地址。
pub mod amd_zen {
    pub const MSR_PWR_UNIT: u32 = 0xC001_0299;
    pub const MSR_PKG_ENERGY_STAT: u32 = 0xC001_029B;
    /// Tctl = [31:21] × 0.125 °C，位 19 置位时再减 49 °C。
    /// Tdie 共用该地址，部分型号需要从 Tctl 扣除额外温度偏移。
    pub const THM_TCON_CUR_TMP: u32 = 0x0005_9800;
    /// Model 0x31、0x71、0x21。
    pub const CCD1_TEMP_ZEN2_ZEN3: u32 = 0x0005_9954;
    /// Model 0x61、0x44。
    pub const CCD1_TEMP_ZEN4_ZEN5: u32 = 0x0005_9B08;
    /// CCD 地址 = 首地址 + 从零开始的索引 × 步长。该版本按低 12 位 × 0.125 - 305 °C 换算。
    pub const CCD_TEMP_STRIDE: u32 = 4;
}

/// AMD Amd10Cpu：温度字段 [31:21]，单位 0.125 °C。
pub mod amd_legacy {
    /// 默认使用 PCI Miscellaneous Control 配置空间偏移。
    pub const PCI_REPORTED_TEMP_CTRL: u32 = 0xA4;
    /// Family 15h、Model 60h 至 7Fh 改用 SMU 地址。
    pub const SMU_REPORTED_TEMP_CTRL: u32 = 0xD820_0CA4;
}
