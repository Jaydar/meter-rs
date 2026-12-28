//! 路由查询、添加、删除和参数校验。

use anyhow::{Context, Result, bail};
use tokio::process::Command as TokioCommand;

use crate::win32::{self, powershell_command};

/// 系统路由记录，保留地址族、接口和存储位置，供列表筛选与删除使用。
pub struct RouteEntry {
    pub address_family: String,
    pub destination: String,
    pub adapter_id: String,
    pub interface_index: String,
    pub adapter: String,
    pub gateway: String,
    pub metric: String,
    pub source: String,
}

/// 读取 IPv4、IPv6 的活动和永久路由，并补齐接口名称。
pub async fn routes_async() -> Result<Vec<RouteEntry>> {
    let script = r#"
        $adapters = @{}
        Get-NetAdapter -IncludeHidden | ForEach-Object {
            $adapters[[int]$_.InterfaceIndex] = @{ Id = "$($_.InterfaceGuid)".ToUpper(); Name = $_.Name }
        }
        'IPv4', 'IPv6' | ForEach-Object {
            $family = $_
            'PersistentStore', 'ActiveStore' | ForEach-Object {
                $store = $_
                Get-NetRoute -AddressFamily $family -PolicyStore $store -ErrorAction SilentlyContinue |
                    Sort-Object DestinationPrefix, InterfaceIndex, RouteMetric |
                    ForEach-Object {
                        $route = $_
                        $index = [int]$route.InterfaceIndex
                        $adapter = $adapters[$index]
                        $id = if ($null -ne $adapter) { $adapter.Id } else { '' }
                        $name = if ($index -eq 0) { 'None' }
                            elseif ($null -ne $adapter) { "$($adapter.Name)($index)" }
                            else { "接口 $index" }
                        $gateway = if ($route.NextHop -eq '0.0.0.0' -or $route.NextHop -eq '::') { '在链路上' } else { $route.NextHop }
                        "$family`t$($route.DestinationPrefix)`t$id`t$index`t$name`t$gateway`t$($route.RouteMetric)`t$store"
                    }
            }
        }
    "#;
    let output = TokioCommand::from(powershell_command(script)).output().await.context("run Get-NetRoute failed")?;
    if !output.status.success() {
        bail!("{}", String::from_utf8_lossy(&output.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&output.stdout).lines().filter_map(parse_route_entry).collect())
}

/// 在后台执行路由添加，并把执行结果返回给页面。
pub async fn add_route_async(destination: String, next_hop: String, address_family: String, policy_store: String, interface_index: String, metric: String) -> Result<()> {
    tokio::task::spawn_blocking(move || {
        let address_family = normalize_address_family(&address_family)?;
        let destination = normalize_route_destination(&destination, address_family)?;
        let next_hop = normalize_next_hop(&next_hop, address_family)?;
        let policy_store = normalize_policy_store(&policy_store)?;
        let interface_index = normalize_interface_index(&interface_index)?;
        let metric = normalize_route_metric(&metric)?;
        let script = if address_family == "IPv4" && policy_store == "PersistentStore" {
            let (address, prefix) = destination.split_once('/').context("invalid IPv4 route destination")?;
            let prefix = prefix.parse::<u32>().context("invalid IPv4 route prefix")?;
            let mask = std::net::Ipv4Addr::from(u32::MAX.checked_shl(32 - prefix).unwrap_or(0)).to_string();
            let metric = metric.unwrap_or(1).to_string();
            let interface_arg = interface_index.map(|interface_index| format!(" if {interface_index}")).unwrap_or_default();
            tracing::info!("add route command: route -p add {address} mask {mask} {next_hop} metric {metric}{interface_arg}");
            format!("route.exe -p add {address} mask {mask} {next_hop} metric {metric}{interface_arg}")
        } else {
            let interface_arg = interface_index.map(|interface_index| format!(" -InterfaceIndex {interface_index}")).unwrap_or_default();
            let metric_arg = metric.map(|metric| format!(" -RouteMetric {metric}")).unwrap_or_default();
            let script = format!("New-NetRoute -AddressFamily {address_family} -DestinationPrefix '{}' -NextHop '{}' -PolicyStore {}{}{} -ErrorAction Stop | Out-Null", destination, next_hop, policy_store, interface_arg, metric_arg);
            tracing::info!("add route command: {script}");
            script
        };
        win32::run_admin_script(&script)
    }).await.context("wait add route task failed")?
}

/// 在后台删除指定路由，不阻塞界面线程。
pub async fn delete_route_async(destination: String, interface_index: String, address_family: String, source: String) -> Result<()> {
    tokio::task::spawn_blocking(move || {
        let address_family = normalize_address_family(&address_family)?;
        let source = normalize_policy_store(&source)?;
        let destination = normalize_route_destination(&destination, address_family)?;
        let interface_index = normalize_interface_index(&interface_index)?;
        let script = if address_family == "IPv4" && source == "PersistentStore" {
            let (address, _) = destination.split_once('/').context("invalid IPv4 route destination")?;
            let interface_arg = interface_index.map(|interface_index| format!(" if {interface_index}")).unwrap_or_default();
            tracing::info!("Windows command: route delete {}", address);
            format!("route.exe delete {address}{interface_arg}")
        } else {
            let destination = destination.replace('\'', "''");
            let interface_index = interface_index.map(|value| value.to_string()).unwrap_or_default();
            let interface_index = interface_index.replace('\'', "''");
            let source = source.replace('\'', "''");
            let script = format!("$destination = '{}'; $index = '{}'; $source = '{}'; if ($index -eq '') {{ throw '未找到接口' }}; Get-NetRoute -DestinationPrefix $destination -InterfaceIndex ([int]$index) -AddressFamily {address_family} -PolicyStore $source -ErrorAction Stop | Remove-NetRoute -Confirm:$false", destination, interface_index, source);
            script
        };
        win32::run_admin_script(&script)
    }).await.context("wait delete route task failed")?
}

/// 解析路由记录，保留接口标识和存储位置供后续操作使用。
fn parse_route_entry(line: &str) -> Option<RouteEntry> {
    let parts = line.split('\t').collect::<Vec<_>>();
    if parts.len() < 8 || parts[1].trim().is_empty() || parts[3].trim().is_empty() {
        return None;
    }
    Some(RouteEntry { address_family: parts[0].trim().to_string(), destination: parts[1].trim().to_string(), adapter_id: parts[2].trim().to_string(), interface_index: parts[3].trim().to_string(), adapter: parts[4].trim().to_string(), gateway: parts[5].trim().to_string(), metric: parts[6].trim().to_string(), source: parts[7].trim().to_string() })
}

/// 校验目标地址与前缀长度，返回标准 CIDR 字符串。
fn normalize_route_destination(destination: &str, address_family: &str) -> Result<String> {
    let value = destination.trim();
    let parts = value.split('/').collect::<Vec<_>>();
    if parts.len() != 2 || (address_family == "IPv4" && parts[0].parse::<std::net::Ipv4Addr>().is_err()) || (address_family == "IPv6" && parts[0].parse::<std::net::Ipv6Addr>().is_err()) {
        bail!("路由格式错误");
    }
    let prefix = parts[1].parse::<u8>().context("路由掩码错误")?;
    if prefix > if address_family == "IPv4" { 32 } else { 128 } {
        bail!("路由掩码错误");
    }
    Ok(format!("{}/{}", parts[0], prefix))
}

/// 解析可选跃点值；空输入表示使用系统默认值。
fn normalize_route_metric(metric: &str) -> Result<Option<u32>> {
    let value = metric.trim();
    if value.is_empty() {
        return Ok(None);
    }
    let metric = value.parse::<u32>().context("跃点格式错误")?;
    Ok(Some(metric))
}

/// 校验网关地址是否与所选地址族一致。
fn normalize_next_hop(next_hop: &str, address_family: &str) -> Result<String> {
    let value = next_hop.trim();
    if (address_family == "IPv4" && value.parse::<std::net::Ipv4Addr>().is_err()) || (address_family == "IPv6" && value.parse::<std::net::Ipv6Addr>().is_err()) {
        bail!("网关格式错误");
    }
    Ok(value.to_string())
}

/// 只接受受支持的 IPv4、IPv6 地址族。
fn normalize_address_family(address_family: &str) -> Result<&'static str> {
    match address_family {
        "IPv4" => Ok("IPv4"),
        "IPv6" => Ok("IPv6"),
        _ => bail!("地址类型错误"),
    }
}

/// 校验路由存储位置，只接受活动路由或永久路由。
fn normalize_policy_store(policy_store: &str) -> Result<&'static str> {
    match policy_store.trim() {
        "ActiveStore" => Ok("ActiveStore"),
        "PersistentStore" => Ok("PersistentStore"),
        _ => bail!("路由类型错误"),
    }
}

/// 解析可选接口编号；空输入保留为 None。
fn normalize_interface_index(interface_index: &str) -> Result<Option<u32>> {
    let value = interface_index.trim();
    if value.is_empty() {
        return Ok(None);
    }
    let index = value.parse::<u32>().context("接口编号格式错误")?;
    Ok(Some(index))
}
