//! 端口转发查询、增删改和参数校验。

use anyhow::{Context, Result, bail};
use tokio::process::Command as TokioCommand;

use crate::win32::{self, powershell_command};

/// 端口转发规则，包含协议类型、监听端点和目标端点。
pub struct PortProxyEntry {
    pub proxy_type: String,
    pub listen_address: String,
    pub listen_port: String,
    pub connect_address: String,
    pub connect_port: String,
}

/// 异步读取端口转发规则，供页面打开和刷新时使用。
pub async fn port_proxies_async() -> Result<Vec<PortProxyEntry>> {
    let script = r#"
        'v4tov4', 'v4tov6', 'v6tov4', 'v6tov6' | ForEach-Object {
            $type = $_
            netsh interface portproxy show $type | Select-Object -Skip 5 | ForEach-Object {
                $parts = $_.Trim() -split '\s+'
                if ($parts.Count -eq 4) {
                    "$type`t$($parts[0])`t$($parts[1])`t$($parts[2])`t$($parts[3])"
                }
            }
        }
    "#;
    let output = TokioCommand::from(powershell_command(script)).output().await.context("run netsh portproxy show failed")?;
    if !output.status.success() {
        bail!("{}", String::from_utf8_lossy(&output.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&output.stdout).lines().filter_map(parse_port_proxy_entry).collect())
}

/// 在后台添加端口转发规则，并返回授权或执行错误。
pub async fn add_port_proxy_async(proxy_type: String, listen_address: String, listen_port: String, connect_address: String, connect_port: String) -> Result<()> {
    tokio::task::spawn_blocking(move || {
        let script = port_proxy_script(&proxy_type, &listen_address, &listen_port, Some((&connect_address, &connect_port)))?;
        win32::run_admin_script(&script)
    }).await.context("wait add port proxy task failed")?
}

/// 先校验新旧规则，再在一次管理员授权中删除旧规则并添加新规则。
pub async fn edit_port_proxy_async(old_proxy_type: String, old_listen_address: String, old_listen_port: String, proxy_type: String, listen_address: String, listen_port: String, connect_address: String, connect_port: String) -> Result<()> {
    let delete = port_proxy_script(&old_proxy_type, &old_listen_address, &old_listen_port, None)?;
    let add = port_proxy_script(&proxy_type, &listen_address, &listen_port, Some((&connect_address, &connect_port)))?;
    tokio::task::spawn_blocking(move || win32::run_admin_script(&format!("{delete}\n{add}"))).await.context("wait edit port proxy task failed")?
}

/// 在后台删除端口转发规则，并返回执行结果。
pub async fn delete_port_proxy_async(proxy_type: String, listen_address: String, listen_port: String) -> Result<()> {
    tokio::task::spawn_blocking(move || {
        let script = port_proxy_script(&proxy_type, &listen_address, &listen_port, None)?;
        win32::run_admin_script(&script)
    }).await.context("wait delete port proxy task failed")?
}

/// 在后台清空端口转发规则，不阻塞界面线程。
pub async fn reset_port_proxies_async() -> Result<()> {
    tokio::task::spawn_blocking(|| {
        tracing::info!("Windows command: netsh interface portproxy reset");
        win32::run_admin_script("netsh.exe interface portproxy reset")
    }).await.context("wait reset port proxies task failed")?
}

/// 校验端口转发参数并生成命令，附带原生命令退出码检查。
fn port_proxy_script(proxy_type: &str, listen_address: &str, listen_port: &str, target: Option<(&str, &str)>) -> Result<String> {
    let proxy_type = normalize_port_proxy_type(proxy_type)?;
    let listen_address = normalize_ip_address(listen_address, "监听地址", proxy_type.starts_with("v4"))?;
    let listen_port = normalize_port(listen_port, "监听端口")?;
    let script = if let Some((connect_address, connect_port)) = target {
        let connect_address = normalize_ip_address(connect_address, "目标地址", proxy_type.ends_with("v4"))?;
        let connect_port = normalize_port(connect_port, "目标端口")?;
        format!("netsh.exe interface portproxy add {proxy_type} listenaddress={listen_address} listenport={listen_port} connectaddress={connect_address} connectport={connect_port}")
    } else {
        format!("netsh.exe interface portproxy delete {proxy_type} listenaddress={listen_address} listenport={listen_port}")
    };
    tracing::info!("Windows command: {script}");
    Ok(format!("{script}; if ($LASTEXITCODE -ne 0) {{ throw \"端口转发命令失败，退出码 $LASTEXITCODE\" }}"))
}

/// 解析端口转发记录，并把协议类型转成页面显示名称。
fn parse_port_proxy_entry(line: &str) -> Option<PortProxyEntry> {
    let parts = line.split('\t').collect::<Vec<_>>();
    if parts.len() != 5 {
        return None;
    }
    let proxy_type = match parts[0] {
        "v4tov4" => "V4 to V4",
        "v4tov6" => "V4 to V6",
        "v6tov4" => "V6 to V4",
        "v6tov6" => "V6 to V6",
        value => value,
    };
    Some(PortProxyEntry { proxy_type: proxy_type.to_string(), listen_address: parts[1].to_string(), listen_port: parts[2].to_string(), connect_address: parts[3].to_string(), connect_port: parts[4].to_string() })
}

/// 校验监听或目标 IP，并用字段名说明输入错误。
fn normalize_ip_address(address: &str, name: &str, ipv4: bool) -> Result<String> {
    let address = address.trim();
    if (ipv4 && address.parse::<std::net::Ipv4Addr>().is_err()) || (!ipv4 && address.parse::<std::net::Ipv6Addr>().is_err()) {
        bail!("{name}格式错误");
    }
    Ok(address.to_string())
}

/// 将页面协议名称转为 netsh 接受的端口转发类型。
fn normalize_port_proxy_type(proxy_type: &str) -> Result<&'static str> {
    match proxy_type {
        "v4tov4" | "V4 to V4" => Ok("v4tov4"),
        "v4tov6" | "V4 to V6" => Ok("v4tov6"),
        "v6tov4" | "V6 to V4" => Ok("v6tov4"),
        "v6tov6" | "V6 to V6" => Ok("v6tov6"),
        _ => bail!("转发类型错误"),
    }
}

/// 校验端口号，拒绝零值和超出 u16 范围的输入。
fn normalize_port(port: &str, name: &str) -> Result<u16> {
    let port = port.trim().parse::<u16>().with_context(|| format!("{name}格式错误"))?;
    if port == 0 {
        bail!("{name}格式错误");
    }
    Ok(port)
}
