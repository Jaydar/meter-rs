//! 网卡查询、MAC 修改和网卡重启。

use anyhow::{Context, Result, bail};
use tokio::process::Command as TokioCommand;
use tracing::error;

use crate::win32::{self, powershell_command};

/// 网卡列表中的一条记录，包含当前 MAC、原始 MAC 和默认网关。
pub struct NetworkAdapter {
    pub id: String,
    pub name: String,
    pub interface_index: String,
    pub current_mac: String,
    pub mac: String,
    pub gateway: String,
}

/// 异步读取网卡列表，避免查询系统信息时阻塞界面线程。
pub async fn network_adapters_async() -> Result<Vec<NetworkAdapter>> {
    let script = r#"
        Get-NetAdapter |
            Where-Object { $_.InterfaceDescription -notmatch 'Bluetooth' -and $_.Name -notmatch 'Bluetooth|蓝牙' } |
            Sort-Object Name |
            ForEach-Object {
                $id = "$($_.InterfaceGuid)".ToUpper()
                $path = Get-ChildItem 'HKLM:\SYSTEM\CurrentControlSet\Control\Class\{4d36e972-e325-11ce-bfc1-08002be10318}' |
                    Where-Object { (Get-ItemProperty $_.PSPath -Name NetCfgInstanceId -ErrorAction SilentlyContinue).NetCfgInstanceId -eq $id } |
                    Select-Object -First 1
                $origin = if ($null -ne $path) {
                    (Get-ItemProperty $path.PSPath -Name NetworrkAddressOrigin -ErrorAction SilentlyContinue).NetworrkAddressOrigin
                } else { $null }
                $config = Get-NetIPConfiguration -InterfaceIndex $_.InterfaceIndex -ErrorAction SilentlyContinue
                $gateway = if ($null -ne $config -and $null -ne $config.IPv4DefaultGateway) {
                    ($config.IPv4DefaultGateway | Select-Object -First 1).NextHop
                } else { '' }
                if ([string]::IsNullOrWhiteSpace($origin)) { $origin = $_.MacAddress }
                "$id`t$($_.Name)`t$($_.InterfaceIndex)`t$($_.MacAddress)`t$origin`t$gateway"
            }
    "#;
    let output = TokioCommand::from(powershell_command(script)).output().await.context("run Get-NetAdapter failed")?;
    if !output.status.success() {
        bail!("{}", String::from_utf8_lossy(&output.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&output.stdout).lines().filter_map(parse_network_adapter).collect())
}

/// 在后台写入网卡 MAC，是否重启网卡由页面另行决定。
pub async fn set_mac_address_async(adapter_id: String, original_mac: String, new_mac: String) -> Result<()> {
    tokio::task::spawn_blocking(move || {
        let original_mac = normalize_mac_address(&original_mac)?;
        let new_mac = normalize_mac_address(&new_mac)?;
        let adapter_id = adapter_id.replace('\'', "''");
        let script = format!("$id = '{}'; $origin = '{}'; $mac = '{}'; $path = Get-ChildItem 'HKLM:\\SYSTEM\\CurrentControlSet\\Control\\Class\\{{4d36e972-e325-11ce-bfc1-08002be10318}}' | Where-Object {{ (Get-ItemProperty $_.PSPath -Name NetCfgInstanceId -ErrorAction SilentlyContinue).NetCfgInstanceId -eq $id }} | Select-Object -First 1; if ($null -eq $path) {{ throw '未找到网卡注册表项' }}; New-ItemProperty -Path $path.PSPath -Name NetworrkAddressOrigin -Value $origin -PropertyType String -Force | Out-Null; New-ItemProperty -Path $path.PSPath -Name NetworkAddress -Value $mac -PropertyType String -Force | Out-Null; $written_origin = (Get-ItemProperty -Path $path.PSPath -Name NetworrkAddressOrigin -ErrorAction Stop).NetworrkAddressOrigin; $written = (Get-ItemProperty -Path $path.PSPath -Name NetworkAddress -ErrorAction Stop).NetworkAddress; if ($written_origin -ne $origin) {{ throw \"写入失败: $($path.PSChildName) NetworrkAddressOrigin=$written_origin\" }}; if ($written -ne $mac) {{ throw \"写入失败: $($path.PSChildName) NetworkAddress=$written\" }}", adapter_id, original_mac, new_mac);
        win32::run_admin_script(&script)
    }).await.context("wait set mac address task failed")?
}

/// 在后台重启指定网卡，并向页面返回执行结果。
pub async fn restart_network_adapter_async(adapter_id: String) -> Result<()> {
    tokio::task::spawn_blocking(move || {
        let adapter_id = adapter_id.replace('\'', "''");
        let script = format!("$id = '{}'; $adapter = Get-NetAdapter | Where-Object {{ $_.InterfaceGuid -eq $id }} | Select-Object -First 1; if ($null -eq $adapter) {{ throw '未找到网卡' }}; $adapter | Disable-NetAdapter -Confirm:$false; Start-Sleep -Seconds 1; $adapter | Enable-NetAdapter -Confirm:$false", adapter_id);
        win32::run_admin_script(&script)
    }).await.context("wait restart adapter task failed")?
}

/// 解析制表符分隔的网卡记录；缺少必填字段时丢弃该行。
fn parse_network_adapter(line: &str) -> Option<NetworkAdapter> {
    let parts = line.split('\t').collect::<Vec<_>>();
    if parts.len() < 5 || parts[0].trim().is_empty() || parts[1].trim().is_empty() {
        return None;
    }
    let current_mac = normalize_mac_address(parts[3].trim())
        .map(|address| address.as_bytes().chunks(2).map(|pair| std::str::from_utf8(pair).unwrap_or("")).collect::<Vec<_>>().join("-"))
        .unwrap_or_else(|err| {
            error!("parse adapter current MAC failed: {}", err);
            parts[3].trim().to_string()
        });
    let mac = normalize_mac_address(parts[4].trim())
        .map(|address| address.as_bytes().chunks(2).map(|pair| std::str::from_utf8(pair).unwrap_or("")).collect::<Vec<_>>().join("-"))
        .unwrap_or_else(|err| {
            error!("parse adapter MAC failed: {}", err);
            parts[4].trim().to_string()
        });
    Some(NetworkAdapter { id: parts[0].trim().to_string(), name: parts[1].trim().to_string(), interface_index: parts[2].trim().to_string(), current_mac, mac, gateway: parts.get(5).map(|part| part.trim().to_string()).unwrap_or_default() })
}

/// 接受连续或横线分隔的 MAC，返回不含分隔符的大写地址。
fn normalize_mac_address(mac: &str) -> Result<String> {
    let value = mac.trim().to_ascii_uppercase();
    let valid_plain = value.len() == 12 && value.chars().all(|c| c.is_ascii_hexdigit());
    let valid_dash = value.len() == 17 && value.split('-').count() == 6 && value.split('-').all(|part| part.len() == 2 && part.chars().all(|c| c.is_ascii_hexdigit()));
    if !valid_plain && !valid_dash {
        bail!("MAC 地址格式错误");
    }
    let value = value.replace('-', "");
    if value.len() != 12 || !value.chars().all(|c| c.is_ascii_hexdigit()) {
        bail!("MAC 地址格式错误");
    }
    Ok(value)
}
