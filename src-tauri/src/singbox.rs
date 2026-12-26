//! sing-box 配置生成器（对应 ProxyManager 的 generate*Config 系列方法）。
//!
//! 生成 sing-box 1.14.x 格式配置。纯逻辑，可单测。

use crate::config::{
    Network, Protocol, ProxyMode, Security, ServerConfig, UserConfig,
};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::net::IpAddr;
use std::path::PathBuf;
use std::str::FromStr;

pub const CLASH_API_PORT: u16 = 9091;

const PRIVATE_IP_CIDRS: &[&str] = &[
    "10.0.0.0/8",
    "172.16.0.0/12",
    "192.168.0.0/16",
    "127.0.0.0/8",
    "169.254.0.0/16",
    "224.0.0.0/4",
    "240.0.0.0/4",
    "::1/128",
    // 不能用 fc00::/7：fakeip 的 inet6_range 是 fc00::/18，完全落在 fc00::/7 内，
    // TUN 模式下 IPv6-first 站点（如 Google、login.microsoftonline.com）的 AAAA fakeip
    // 连接会被这条私有段规则吞成 direct，拨一个不可路由的 ULA 地址 → 挂；
    // 走 IPv4 fakeip 198.18/15 的请求不受影响，所以症状是偶发而非全挂。
    // fd00::/8 与 fc00::/18 完全不重叠，且实际 ULA 部署几乎都用 fd00::/8
    // （fc00::/8 的 L=0 未定义），内网 IPv6 直连能力保留。
    // 与 Android 端 SingBoxConfigGenerator.PRIVATE_IP_CIDRS 保持一致（commit dfccbf3）。
    "fd00::/8",
    "fe80::/10",
    "ff00::/8",
];

// ---------------------------------------------------------------------------
// sing-box JSON 结构（snake_case，与 sing-box 配置键一致）
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SingBoxLogConfig {
    pub level: String,
    pub timestamp: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SingBoxDnsServer {
    pub tag: String,
    #[serde(rename = "type")]
    pub server_type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub server: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detour: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub inet4_range: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub inet6_range: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct SingBoxDnsRule {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rule_set: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub query_type: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub domain: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub domain_suffix: Option<Vec<String>>,
    /// DNS 规则动作，缺省（None）等同 route（按 `server` 转发）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub action: Option<String>,
    /// action=predefined 时的应答码
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rcode: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub server: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SingBoxDnsConfig {
    pub servers: Vec<SingBoxDnsServer>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rules: Option<Vec<SingBoxDnsRule>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[serde(rename = "final")]
    pub final_: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct SingBoxInbound {
    #[serde(rename = "type")]
    pub inbound_type: String,
    pub tag: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub listen: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub listen_port: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub interface_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub address: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mtu: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auto_route: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub strict_route: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stack: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dns_mode: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub route_exclude_address: Option<Vec<String>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct SingBoxTlsConfig {
    pub enabled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub server_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub insecure: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub alpn: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub utls: Option<SingBoxUtlsConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reality: Option<SingBoxRealityConfig>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SingBoxUtlsConfig {
    pub enabled: bool,
    pub fingerprint: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SingBoxRealityConfig {
    pub enabled: bool,
    pub public_key: String,
    pub short_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct SingBoxObfsConfig {
    #[serde(rename = "type")]
    pub obfs_type: String,
    pub password: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min_packet_size: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_packet_size: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct SingBoxTransportConfig {
    #[serde(rename = "type")]
    pub transport_type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub headers: Option<HashMap<String, String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub service_name: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct SingBoxOutbound {
    #[serde(rename = "type")]
    pub outbound_type: String,
    pub tag: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub server: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub server_port: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outbounds: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub interval: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tolerance: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub interrupt_exist_connections: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub uuid: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub flow: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub packet_encoding: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub password: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub up_mbps: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub down_mbps: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub obfs: Option<SingBoxObfsConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub network: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub server_ports: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hop_interval: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hop_interval_max: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bbr_profile: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disable_chrome_parrot: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tls: Option<SingBoxTlsConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub transport: Option<SingBoxTransportConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub domain_resolver: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct SingBoxRouteRule {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub inbound: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub protocol: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rule_set: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub domain: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub domain_suffix: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub domain_keyword: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub domain_regex: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ip_cidr: Option<Vec<String>>,
    pub action: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outbound: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SingBoxRuleSet {
    pub tag: String,
    #[serde(rename = "type")]
    pub rule_set_type: String,
    pub format: String,
    pub path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct SingBoxRouteConfig {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rule_set: Option<Vec<SingBoxRuleSet>>,
    pub rules: Vec<SingBoxRouteRule>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_domain_resolver: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auto_detect_interface: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[serde(rename = "final")]
    pub final_: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct SingBoxExperimental {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_file: Option<SingBoxCacheFile>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub clash_api: Option<SingBoxClashApi>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SingBoxCacheFile {
    pub enabled: bool,
    pub path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SingBoxClashApi {
    pub external_controller: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub secret: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SingBoxConfig {
    pub log: SingBoxLogConfig,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dns: Option<SingBoxDnsConfig>,
    pub inbounds: Vec<SingBoxInbound>,
    pub outbounds: Vec<SingBoxOutbound>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub route: Option<SingBoxRouteConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub experimental: Option<SingBoxExperimental>,
}

// ---------------------------------------------------------------------------
// 生成上下文（平台相关路径）
// ---------------------------------------------------------------------------

pub struct GenContext {
    /// 用户数据目录（cache.db、singbox 日志）
    pub user_data_dir: PathBuf,
    /// .srs 规则数据目录
    pub data_dir: PathBuf,
}

fn is_tun_mode(proxy_mode_type: &str) -> bool {
    proxy_mode_type.to_lowercase() != "systemproxy"
}

/// 0=不是IP，4=IPv4，6=IPv6（对应 net.isIP）
fn ip_version(addr: &str) -> u8 {
    match IpAddr::from_str(addr) {
        Ok(IpAddr::V4(_)) => 4,
        Ok(IpAddr::V6(_)) => 6,
        Err(_) => 0,
    }
}

fn is_loopback_ip(ip: &str) -> bool {
    ip.starts_with("127.") || ip == "::1"
}

fn is_docker_bridge_ip(ip: &str) -> bool {
    if ip.contains(':') {
        return false;
    }
    let parts: Vec<&str> = ip.split('.').collect();
    if parts.len() != 4 {
        return false;
    }
    matches!(
        (parts[0].parse::<u8>(), parts[1].parse::<u8>()),
        (Ok(172), Ok(b)) if (16..=31).contains(&b)
    )
}

fn parse_resolv_conf(path: &str) -> Vec<String> {
    let content = match std::fs::read_to_string(path) {
        Ok(c) => c,
        Err(_) => return vec![],
    };
    content
        .lines()
        .filter_map(|line| {
            let t = line.trim();
            t.strip_prefix("nameserver ")
                .map(|ip| ip.trim().to_string())
                .filter(|ip| !ip.is_empty())
        })
        .collect()
}

/// 兜底公共 DNS：任何平台都探测不到系统上游 DNS 时使用。
///
/// 必须让「dns-local 上游」「TUN route_exclude_address」「上游 DNS 直连规则」
/// 三处取自同一份列表：否则会出现 dns-local 用了某个 IP、但该 IP 既未被 TUN 排除、
/// 也无直连规则的情况，DNS 查询会绕回 TUN 形成死循环或被代理。
pub const FALLBACK_DNS_SERVERS: [&str; 2] = ["223.5.5.5", "119.29.29.29"];

/// TUN 模式下 dns-local 的加密上游（DNSPod DoH，IP 直连免 bootstrap）。
///
/// 必须用 DoH 而非明文 UDP：明文 53 的响应可能被链路注入
pub const TUN_DNS_DOH_SERVER: &str = "120.53.53.53";

/// 系统上游 DNS。
///
/// 关键：TUN 模式下 dns-local 必须用「显式上游」，而这里就是那个上游的来源。
/// Linux 走本模块的 resolv.conf 解析；macOS/Windows 复用 dns 模块。
/// 无论哪个平台，探测结果为空时统一回退到 [`FALLBACK_DNS_SERVERS`]，保证永不为空。
pub fn get_system_dns_servers() -> Vec<String> {
    apply_dns_fallback(detect_system_dns_servers())
}

fn apply_dns_fallback(detected: Vec<String>) -> Vec<String> {
    if detected.is_empty() {
        FALLBACK_DNS_SERVERS
            .iter()
            .map(|s| s.to_string())
            .collect()
    } else {
        detected
    }
}

/// 各平台实际探测逻辑（可能返回空）
fn detect_system_dns_servers() -> Vec<String> {
    #[cfg(target_os = "linux")]
    {
        let usable = |ip: &str| !is_loopback_ip(ip) && !is_docker_bridge_ip(ip);
        for path in ["/etc/resolv.conf", "/run/systemd/resolve/resolv.conf"] {
            let filtered: Vec<String> = parse_resolv_conf(path)
                .into_iter()
                .filter(|ip| usable(ip))
                .collect();
            if !filtered.is_empty() {
                return filtered;
            }
        }
        vec![]
    }
    #[cfg(not(target_os = "linux"))]
    {
        crate::dns::get_system_dns_servers()
    }
}

fn server_outbound_tag(server_id: &str) -> String {
    format!("proxy-{}", server_id)
}

/// 运行时 proxy selector 的目标 tag（对应 getProxyTargetTag）
pub fn get_proxy_target_tag(config: &UserConfig) -> String {
    let is_group = config.selected_group_id.is_some() && !get_active_servers(config).is_empty();
    if is_group {
        return format!("group-{}", config.selected_group_id.as_deref().unwrap_or(""));
    }
    match &config.selected_server_id {
        Some(id) => server_outbound_tag(id),
        None => "direct".to_string(),
    }
}

fn get_active_servers<'a>(config: &'a UserConfig) -> Vec<&'a ServerConfig> {
    if let Some(ref gid) = config.selected_group_id {
        if let Some(group) = config.server_groups.iter().find(|g| &g.id == gid) {
            if !group.server_ids.is_empty() {
                let members: Vec<&ServerConfig> = config
                    .servers
                    .iter()
                    .filter(|s| group.server_ids.contains(&s.id))
                    .collect();
                if !members.is_empty() {
                    return members;
                }
            }
        }
    }
    if let Some(ref sid) = config.selected_server_id {
        if let Some(s) = config.servers.iter().find(|s| &s.id == sid) {
            return vec![s];
        }
    }
    vec![]
}

fn mode_selections(mode: &ProxyMode) -> (&'static str, &'static str, &'static str) {
    match mode {
        ProxyMode::Global => ("proxy", "proxy", "proxy"),
        ProxyMode::Direct => ("direct", "direct", "direct"),
        // 智能模式：国内直连、境外代理、兜底代理（与 TS 注释一致）
        ProxyMode::Smart => ("direct", "proxy", "proxy"),
    }
}

// ---------------------------------------------------------------------------
// 主入口
// ---------------------------------------------------------------------------

pub fn generate_singbox_config(
    config: &UserConfig,
    ctx: &GenContext,
) -> Result<SingBoxConfig, String> {
    let active = get_active_servers(config);
    if active.is_empty() {
        return Err("未选择服务器或分组".to_string());
    }
    let is_group = config.selected_group_id.as_ref().map(|gid| {
        config
            .server_groups
            .iter()
            .any(|g| &g.id == gid && !g.server_ids.is_empty())
    }).unwrap_or(false);

    Ok(SingBoxConfig {
        log: generate_log_config(config, ctx),
        dns: Some(generate_dns_config(config)),
        inbounds: generate_inbounds(config),
        outbounds: generate_outbounds(config, &active, is_group),
        route: Some(generate_route_config(config, ctx)),
        experimental: Some(SingBoxExperimental {
            cache_file: Some(SingBoxCacheFile {
                enabled: true,
                path: ctx.user_data_dir.join("cache.db").to_string_lossy().into_owned(),
            }),
            clash_api: Some(SingBoxClashApi {
                external_controller: format!("127.0.0.1:{}", CLASH_API_PORT),
                secret: None,
            }),
        }),
    })
}

fn generate_log_config(config: &UserConfig, ctx: &GenContext) -> SingBoxLogConfig {
    // TUN 模式下日志仅写入文件，debug 级别会产生海量 DNS/路由日志并快速膨胀
    // （实测数小时可达数百 MB），默认降为 info；需要排障时可在应用层切换。
    let mut out = SingBoxLogConfig {
        level: "info".to_string(),
        timestamp: true,
        output: None,
    };
    // TUN 模式下提权运行抓不到 stdout，输出到文件
    if is_tun_mode(&config.proxy_mode_type.to_string()) {
        out.output = Some(
            ctx.user_data_dir
                .join("singbox.log")
                .to_string_lossy()
                .into_owned(),
        );
    }
    out
}

/// 从探测到的系统 DNS 列表中挑一个可用作「内网域名真实解析」的上游。
///
/// TUN 模式下系统 DNS 可能已被指向 TUN 劫持地址（172.19.x / fdfe:dcba::），
/// 这类地址不能作为上游（查询会绕回 sing-box 自己形成死循环）。回环地址同理。
/// 一个可用地址都找不到时返回 None，真实解析域名会回退到 dns-local。
fn pick_intranet_dns(servers: &[String]) -> Option<String> {
    servers
        .iter()
        .find(|ip| {
            !ip.is_empty()
                && !ip.starts_with("127.")
                && ip.as_str() != "::1"
                && !crate::dns::is_tun_internal_address(ip)
        })
        .cloned()
}

fn generate_dns_config(config: &UserConfig) -> SingBoxDnsConfig {
    let tun = is_tun_mode(&config.proxy_mode_type.to_string());

    let mut servers = Vec::new();
    // 标记了「真实解析」的内网域名所用的上游 tag。
    // 系统代理模式下 dns-local 就是 local（系统 DNS），直接用它即可；
    // TUN 模式下 dns-local 是公共 DoH，解析不了企业内网域名，需另开 dns-intranet。
    let mut real_dns_tag = "dns-local".to_string();
    if tun {
        // TUN 模式下系统 DNS 已被指向 TUN 劫持地址，此时若用 type:'local'，
        // 解析会绕回 sing-box 自己形成死循环（代理服务器域名解析超时、direct 拿到 fakeip 而连不通）。
        // 上游用 DoH 加密查询（IP 直连免 bootstrap）而非明文 UDP：既防明文 53 的
        // 链路注入，也不依赖可能返回陈旧/被污染记录的单一明文上游。
        // 注意：detour 不能指定 "direct" —— sing-box 会以
        // "detour to an empty direct outbound makes no sense" 直接致命退出（启动即崩）。
        servers.push(SingBoxDnsServer {
            tag: "dns-local".to_string(),
            server_type: "https".to_string(),
            server: Some(TUN_DNS_DOH_SERVER.to_string()),
            detour: None,
            inet4_range: None,
            inet6_range: None,
        });

        // 企业内网域名在公共 DNS 上是 NXDOMAIN，
        // 只能由系统内网 DNS（如公司 10.x 上的 AD/DNS）解析。公共 DoH 无法满足，
        // 故新增一个走系统内网 DNS 的上游，供「绕过 FakeIP / 真实解析」的域名使用。
        // 该 IP 来自 get_system_dns_servers()，与 TUN exclude / 上游 DNS 直连规则
        // 取自同一份列表，查询不会绕回 TUN；不指定 detour（见上方致命退出说明）。
        if let Some(intranet) = pick_intranet_dns(&get_system_dns_servers()) {
            servers.push(SingBoxDnsServer {
                tag: "dns-intranet".to_string(),
                server_type: "udp".to_string(),
                server: Some(intranet),
                detour: None,
                inet4_range: None,
                inet6_range: None,
            });
            real_dns_tag = "dns-intranet".to_string();
        }
    } else {
        servers.push(SingBoxDnsServer {
            tag: "dns-local".to_string(),
            server_type: "local".to_string(),
            server: None,
            detour: None,
            inet4_range: None,
            inet6_range: None,
        });
    }
    servers.push(SingBoxDnsServer {
        tag: "fakeip".to_string(),
        server_type: "fakeip".to_string(),
        server: None,
        detour: None,
        inet4_range: Some("198.18.0.0/15".to_string()),
        inet6_range: Some("fc00::/18".to_string()),
    });

    let mut rules = Vec::new();

    // HTTPS/SVCB 查询（type 65/64）直接返回空 NOERROR，不下发任何 HTTPS RR。
    //
    // 原因：TUN 模式下 dns-local 是直连公共 DoH（120.53.53.53），它返回的 HTTPS 记录
    // 带有被污染的 ipv4hint/ipv6hint（hint IP 落在无关网段，如 Facebook 的 2a03:2880:...face:b00c）。
    // WebKit 会按 RFC 9460 直接连接 hint IP（不走 fakeip、不按域名分流）→ TLS 失败 → 白屏；
    // Chrome 忽略 hint 只查 A/AAAA，所以同一网络下 Chrome 正常。
    // 回空应答后客户端回退到 A/AAAA，这两类走下方 fakeip/真实 DNS 规则，行为一致。
    rules.push(SingBoxDnsRule {
        query_type: Some(vec!["HTTPS".to_string(), "SVCB".to_string()]),
        action: Some("predefined".to_string()),
        rcode: Some("NOERROR".to_string()),
        server: None,
        ..Default::default()
    });

    // 代理服务器域名走本地 DNS（避免死循环）；用全部节点（热切换兼容）
    let mut proxy_domains: HashSet<String> = HashSet::new();
    for s in &config.servers {
        if !s.address.is_empty() && ip_version(&s.address) == 0 {
            proxy_domains.insert(s.address.clone());
        }
    }
    if !proxy_domains.is_empty() {
        let mut domains: Vec<String> = proxy_domains.into_iter().collect();
        domains.sort();
        rules.push(SingBoxDnsRule {
            domain: Some(domains),
            server: Some("dns-local".to_string()),
            ..Default::default()
        });
    }

    // 需要真实解析的域名：显式勾选 bypassFakeIP，或策略为直连的域名。
    //
    // 直连域名必须拿真实 IP：fakeip（198.18.x）是虚拟地址，直连出站拨它必然连不通。
    // 企业内网域名（公网 DNS 为 NXDOMAIN）也必须走系统内网 DNS 才能解析。
    // 两类都归到 real_dns_tag（TUN 下为 dns-intranet / 系统内网 DNS）。
    let mut bypass: Vec<String> = Vec::new();
    for rule in &config.custom_rules {
        if !rule.enabled || rule.domains.is_empty() {
            continue;
        }
        let has_flag = rule.bypass_fake_ip == Some(true)
            || rule.action == crate::config::RuleAction::Direct;
        if !has_flag {
            continue;
        }
        for d in &rule.domains {
            bypass.push(d.strip_prefix("*.").unwrap_or(d).to_string());
        }
    }
    if !bypass.is_empty() {
        rules.push(SingBoxDnsRule {
            domain_suffix: Some(bypass),
            server: Some(real_dns_tag),
            ..Default::default()
        });
    }

    // 普通 A/AAAA 查询走 FakeIP
    rules.push(SingBoxDnsRule {
        query_type: Some(vec!["A".to_string(), "AAAA".to_string()]),
        server: Some("fakeip".to_string()),
        ..Default::default()
    });

    SingBoxDnsConfig {
        servers,
        rules: Some(rules),
        final_: Some("dns-local".to_string()),
    }
}

fn generate_inbounds(config: &UserConfig) -> Vec<SingBoxInbound> {
    let mut inbounds = vec![
        SingBoxInbound {
            inbound_type: "http".to_string(),
            tag: "http-in".to_string(),
            listen: Some("127.0.0.1".to_string()),
            listen_port: Some(config.http_port),
            interface_name: None,
            address: None,
            mtu: None,
            auto_route: None,
            strict_route: None,
            stack: None,
            dns_mode: None,
            route_exclude_address: None,
        },
        SingBoxInbound {
            inbound_type: "socks".to_string(),
            tag: "socks-in".to_string(),
            listen: Some("127.0.0.1".to_string()),
            listen_port: Some(config.socks_port),
            interface_name: None,
            address: None,
            mtu: None,
            auto_route: None,
            strict_route: None,
            stack: None,
            dns_mode: None,
            route_exclude_address: None,
        },
    ];

    if is_tun_mode(&config.proxy_mode_type.to_string()) {
        let tun = &config.tun_config;
        let mut exclude = vec!["127.0.0.0/8".to_string(), "::1/128".to_string()];
        // dns-local 的 DoH 上游必须排除在 TUN 路由之外，避免 DNS 查询绕回 TUN
        exclude.push(format!("{}/32", TUN_DNS_DOH_SERVER));
        for ip in get_system_dns_servers() {
            exclude.push(if ip.contains(':') {
                format!("{}/128", ip)
            } else {
                format!("{}/32", ip)
            });
        }
        // 平台差异与 TS 一致：win/mac 用 gvisor，mac 不用 strict_route
        #[cfg(target_os = "macos")]
        let (stack, strict_route) = ("gvisor".to_string(), false);
        #[cfg(target_os = "windows")]
        let (stack, strict_route) = ("gvisor".to_string(), tun.strict_route);
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        let (stack, strict_route) = (tun.stack.to_string(), tun.strict_route);

        inbounds.push(SingBoxInbound {
            inbound_type: "tun".to_string(),
            tag: "tun-in".to_string(),
            listen: None,
            listen_port: None,
            interface_name: tun.interface_name.clone(),
            address: Some(vec![
                tun.inet4_address.clone().unwrap_or_else(|| "172.19.0.1/30".to_string()),
                tun.inet6_address.clone().unwrap_or_else(|| "fdfe:dcba:9876::1/126".to_string()),
            ]),
            mtu: Some(if tun.mtu == 0 { 1400 } else { tun.mtu }),
            auto_route: Some(tun.auto_route),
            strict_route: Some(strict_route),
            stack: Some(stack),
            dns_mode: Some("hijack".to_string()),
            route_exclude_address: Some(exclude),
        });
    }

    inbounds
}

fn generate_outbounds(
    config: &UserConfig,
    active: &[&ServerConfig],
    is_group: bool,
) -> Vec<SingBoxOutbound> {
    // 保留全部节点的出站（Clash API 热切换）
    let server_outbounds: Vec<SingBoxOutbound> = config
        .servers
        .iter()
        .map(|s| generate_proxy_outbound(s, &server_outbound_tag(&s.id)))
        .collect();
    let server_tags: Vec<String> = server_outbounds.iter().map(|o| o.tag.clone()).collect();
    let member_tags: Vec<String> = active
        .iter()
        .map(|s| server_outbound_tag(&s.id))
        .collect();

    let mut group_tags: Vec<String> = Vec::new();
    let mut all_outbounds = server_outbounds;
    let mut proxy_default = if let Some(ref sid) = config.selected_server_id {
        server_outbound_tag(sid)
    } else {
        member_tags.first().cloned().unwrap_or_else(|| "direct".to_string())
    };

    if is_group && !active.is_empty() {
        if let Some(ref gid) = config.selected_group_id {
            let group_tag = format!("group-{}", gid);
            group_tags.push(group_tag.clone());
            all_outbounds.push(SingBoxOutbound {
                outbound_type: "urltest".to_string(),
                tag: group_tag.clone(),
                outbounds: Some(member_tags),
                url: Some("http://www.gstatic.com/generate_204".to_string()),
                interval: Some("10m".to_string()),
                tolerance: Some(50),
                interrupt_exist_connections: Some(true),
                ..Default::default()
            });
            proxy_default = group_tag;
        }
    }

    let (cn, non_cn, fallback) = mode_selections(&config.proxy_mode);
    let mut outbounds = vec![
        generate_selector_outbound("mode-cn", cn),
        generate_selector_outbound("mode-non-cn", non_cn),
        generate_selector_outbound("mode-fallback", fallback),
        SingBoxOutbound {
            outbound_type: "selector".to_string(),
            tag: "proxy".to_string(),
            outbounds: Some(
                group_tags
                    .iter()
                    .chain(server_tags.iter())
                    .cloned()
                    .collect(),
            ),
            default: Some(proxy_default),
            interrupt_exist_connections: Some(true),
            ..Default::default()
        },
    ];
    outbounds.extend(all_outbounds);
    outbounds.push(SingBoxOutbound {
        outbound_type: "direct".to_string(),
        tag: "direct".to_string(),
        ..Default::default()
    });
    outbounds
}

fn generate_selector_outbound(tag: &str, selected: &str) -> SingBoxOutbound {
    SingBoxOutbound {
        outbound_type: "selector".to_string(),
        tag: tag.to_string(),
        outbounds: Some(vec!["direct".to_string(), "proxy".to_string()]),
        default: Some(selected.to_string()),
        interrupt_exist_connections: Some(true),
        ..Default::default()
    }
}

pub fn generate_proxy_outbound(server: &ServerConfig, tag: &str) -> SingBoxOutbound {
    let mut o = SingBoxOutbound {
        outbound_type: server.protocol.to_string(),
        tag: tag.to_string(),
        server: Some(server.address.clone()),
        server_port: Some(server.port),
        domain_resolver: Some("dns-local".to_string()),
        ..Default::default()
    };

    match server.protocol {
        Protocol::Vless => {
            o.uuid = server.uuid.clone();
            o.flow = server.flow.clone();
            o.packet_encoding = Some("xudp".to_string());
        }
        Protocol::Trojan => {
            o.password = server.password.clone();
        }
        Protocol::Hysteria2 => {
            o.password = server.password.clone();
            if let Some(hy2) = &server.hysteria2_settings {
                o.up_mbps = hy2.up_mbps;
                o.down_mbps = hy2.down_mbps;
                if let Some(obfs) = &hy2.obfs {
                    if let (Some(t), Some(pw)) = (obfs.obfs_type.clone(), obfs.password.clone()) {
                        let mut oc = SingBoxObfsConfig {
                            obfs_type: t.clone(),
                            password: pw,
                            ..Default::default()
                        };
                        if t == "gecko" {
                            oc.min_packet_size = obfs.min_packet_size;
                            oc.max_packet_size = obfs.max_packet_size;
                        }
                        o.obfs = Some(oc);
                    }
                }
                o.network = hy2.network.map(|n| n.to_string());
                if let Some(ports) = &hy2.server_ports {
                    if !ports.is_empty() {
                        o.server_ports = Some(ports.clone());
                        o.server_port = None; // 与 server_port 互斥
                        o.hop_interval = hy2.hop_interval.clone();
                        o.hop_interval_max = hy2.hop_interval_max.clone();
                    }
                }
                o.bbr_profile = hy2.bbr_profile.map(|b| b.to_string());
                if hy2.disable_chrome_parrot == Some(true) {
                    o.disable_chrome_parrot = Some(true);
                }
            }
        }
    }

    // TLS 配置（TS 条件：security === 'tls' || tlsSettings 存在）
    let want_tls = server.security == Some(Security::Tls) || server.tls_settings.is_some();
    if want_tls {
        let tls = server.tls_settings.as_ref();
        let mut tc = SingBoxTlsConfig {
            enabled: true,
            server_name: Some(
                tls.and_then(|t| t.server_name.clone())
                    .unwrap_or_else(|| server.address.clone()),
            ),
            insecure: Some(tls.and_then(|t| t.allow_insecure).unwrap_or(false)),
            alpn: tls.and_then(|t| t.alpn.clone()),
            utls: None,
            reality: None,
        };
        if server.protocol != Protocol::Hysteria2 {
            tc.utls = Some(SingBoxUtlsConfig {
                enabled: true,
                fingerprint: tls
                    .and_then(|t| t.fingerprint.clone())
                    .unwrap_or_else(|| "chrome".to_string()),
            });
        }
        o.tls = Some(tc);
    }

    // Reality 配置（会覆盖上面的 tls）
    if server.security == Some(Security::Reality) {
        if let Some(r) = &server.reality_settings {
            let tls = server.tls_settings.as_ref();
            o.tls = Some(SingBoxTlsConfig {
                enabled: true,
                server_name: Some(
                    tls.and_then(|t| t.server_name.clone())
                        .unwrap_or_else(|| server.address.clone()),
                ),
                insecure: None,
                alpn: None,
                utls: Some(SingBoxUtlsConfig {
                    enabled: true,
                    fingerprint: tls
                        .and_then(|t| t.fingerprint.clone())
                        .unwrap_or_else(|| "chrome".to_string()),
                }),
                reality: Some(SingBoxRealityConfig {
                    enabled: true,
                    public_key: r.public_key.clone(),
                    short_id: r.short_id.clone().unwrap_or_default(),
                }),
            });
        }
    }

    // 传输层（hysteria2 除外，非 tcp 才需要）
    if server.protocol != Protocol::Hysteria2 {
        if let Some(net) = &server.network {
            if *net != Network::Tcp {
                o.transport = generate_transport_config(server);
            }
        }
    }

    o
}

fn generate_transport_config(server: &ServerConfig) -> Option<SingBoxTransportConfig> {
    match server.network {
        Some(Network::Ws) => {
            if let Some(ws) = &server.ws_settings {
                return Some(SingBoxTransportConfig {
                    transport_type: "ws".to_string(),
                    path: Some(ws.path.clone().unwrap_or_else(|| "/".to_string())),
                    headers: ws.headers.clone(),
                    service_name: None,
                });
            }
            None
        }
        Some(Network::Grpc) => {
            if let Some(g) = &server.grpc_settings {
                return Some(SingBoxTransportConfig {
                    transport_type: "grpc".to_string(),
                    path: None,
                    headers: None,
                    service_name: Some(g.service_name.clone().unwrap_or_default()),
                });
            }
            None
        }
        _ => None,
    }
}

fn generate_route_config(config: &UserConfig, ctx: &GenContext) -> SingBoxRouteConfig {
    let mut rules: Vec<SingBoxRouteRule> = Vec::new();

    // 协议嗅探必须最前
    rules.push(SingBoxRouteRule {
        action: "sniff".to_string(),
        ..Default::default()
    });
    // DNS 劫持
    rules.push(SingBoxRouteRule {
        protocol: Some("dns".to_string()),
        action: "hijack-dns".to_string(),
        ..Default::default()
    });

    // 代理服务器自身直连（防死循环），域名与 IP 分开
    let active = get_active_servers(config);
    let mut cidrs: HashSet<String> = HashSet::new();
    let mut domains: HashSet<String> = HashSet::new();
    for s in &active {
        if s.address.is_empty() {
            continue;
        }
        match ip_version(&s.address) {
            6 => {
                cidrs.insert(format!("{}/128", s.address));
            }
            4 => {
                cidrs.insert(format!("{}/32", s.address));
            }
            _ => {
                domains.insert(s.address.clone());
            }
        }
    }
    if !cidrs.is_empty() {
        let mut v: Vec<String> = cidrs.into_iter().collect();
        v.sort();
        rules.push(SingBoxRouteRule {
            ip_cidr: Some(v),
            action: "route".to_string(),
            outbound: Some("direct".to_string()),
            ..Default::default()
        });
    }
    if !domains.is_empty() {
        let mut v: Vec<String> = domains.into_iter().collect();
        v.sort();
        rules.push(SingBoxRouteRule {
            domain: Some(v),
            action: "route".to_string(),
            outbound: Some("direct".to_string()),
            ..Default::default()
        });
    }

    // 自定义规则（domain_suffix 统一后缀匹配）
    for rule in &config.custom_rules {
        if !rule.enabled || rule.domains.is_empty() {
            continue;
        }
        let mut ds: Vec<String> = rule
            .domains
            .iter()
            .map(|d| d.strip_prefix("*.").unwrap_or(d).to_string())
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();
        ds.sort();
        let mut r = SingBoxRouteRule {
            action: "route".to_string(),
            domain_suffix: Some(ds),
            ..Default::default()
        };
        match rule.action {
            crate::config::RuleAction::Proxy => r.outbound = Some("proxy".to_string()),
            crate::config::RuleAction::Direct => r.outbound = Some("direct".to_string()),
            // sing-box 1.11 起 block 出站废弃，用 reject 动作
            crate::config::RuleAction::Block => r.action = "reject".to_string(),
        }
        rules.push(r);
    }

    // 私有 IP 直连
    rules.push(SingBoxRouteRule {
        ip_cidr: Some(PRIVATE_IP_CIDRS.iter().map(|s| s.to_string()).collect()),
        action: "route".to_string(),
        outbound: Some("direct".to_string()),
        ..Default::default()
    });

    // 上游 DNS IP 直连（防 TUN 死循环）
    let mut dns_cidrs: HashSet<String> = HashSet::new();
    dns_cidrs.insert(format!("{}/32", TUN_DNS_DOH_SERVER));
    for ip in get_system_dns_servers() {
        dns_cidrs.insert(if ip.contains(':') {
            format!("{}/128", ip)
        } else {
            format!("{}/32", ip)
        });
    }
    if !dns_cidrs.is_empty() {
        let mut v: Vec<String> = dns_cidrs.into_iter().collect();
        v.sort();
        rules.push(SingBoxRouteRule {
            ip_cidr: Some(v),
            action: "route".to_string(),
            outbound: Some("direct".to_string()),
            ..Default::default()
        });
    }

    // GitHub API 直连：更新检查走直连，避免走代理节点共享 IP 触发 GitHub 未认证限流（60 次/小时·IP）
    rules.push(SingBoxRouteRule {
        domain: Some(vec!["api.github.com".to_string()]),
        action: "route".to_string(),
        outbound: Some("direct".to_string()),
        ..Default::default()
    });

    // 智能分流（顺序与 TS 一致：geosite-cn → geosite-!cn → geoip-cn → fallback）
    rules.push(SingBoxRouteRule {
        rule_set: Some("geosite-cn".to_string()),
        action: "route".to_string(),
        outbound: Some("mode-cn".to_string()),
        ..Default::default()
    });
    rules.push(SingBoxRouteRule {
        rule_set: Some("geosite-geolocation-!cn".to_string()),
        action: "route".to_string(),
        outbound: Some("mode-non-cn".to_string()),
        ..Default::default()
    });
    rules.push(SingBoxRouteRule {
        rule_set: Some("geoip-cn".to_string()),
        action: "route".to_string(),
        outbound: Some("mode-cn".to_string()),
        ..Default::default()
    });
    rules.push(SingBoxRouteRule {
        action: "route".to_string(),
        outbound: Some("mode-fallback".to_string()),
        ..Default::default()
    });

    let data = |name: &str| {
        ctx.data_dir
            .join(name)
            .to_string_lossy()
            .into_owned()
    };
    SingBoxRouteConfig {
        rule_set: Some(vec![
            SingBoxRuleSet {
                tag: "geosite-cn".to_string(),
                rule_set_type: "local".to_string(),
                format: "binary".to_string(),
                path: data("geosite-cn.srs"),
            },
            SingBoxRuleSet {
                tag: "geosite-geolocation-!cn".to_string(),
                rule_set_type: "local".to_string(),
                format: "binary".to_string(),
                path: data("geosite-geolocation-!cn.srs"),
            },
            SingBoxRuleSet {
                tag: "geoip-cn".to_string(),
                rule_set_type: "local".to_string(),
                format: "binary".to_string(),
                path: data("geoip-cn.srs"),
            },
        ]),
        rules,
        default_domain_resolver: Some("dns-local".to_string()),
        auto_detect_interface: Some(true),
        final_: Some("direct".to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::default_config;
    use std::net::Ipv6Addr;

    pub fn sample_ctx() -> GenContext {
        GenContext {
            user_data_dir: PathBuf::from("/tmp/flowz-test"),
            data_dir: PathBuf::from("/tmp/flowz-test/data"),
        }
    }

    pub fn sample_config() -> UserConfig {
        let mut cfg = default_config();
        cfg.servers.push(crate::config::ServerConfig {
            id: "srv1".into(),
            name: "test-vless".into(),
            protocol: Protocol::Vless,
            address: "example.com".into(),
            port: 443,
            uuid: Some("11111111-2222-4333-8444-555555555555".into()),
            encryption: Some("none".into()),
            flow: None,
            password: None,
            hysteria2_settings: None,
            network: Some(Network::Ws),
            security: Some(Security::Tls),
            tls_settings: Some(crate::config::TlsSettings {
                server_name: Some("example.com".into()),
                allow_insecure: None,
                alpn: None,
                fingerprint: Some("chrome".into()),
            }),
            reality_settings: None,
            ws_settings: Some(crate::config::WebSocketSettings {
                path: Some("/ws".into()),
                headers: None,
                max_early_data: None,
                early_data_header_name: None,
            }),
            grpc_settings: None,
            http_settings: None,
            group_id: None,
            created_at: None,
            updated_at: None,
        });
        cfg.selected_server_id = Some("srv1".into());
        cfg
    }

    #[test]
    fn full_config_snapshot() {
        let cfg = sample_config();
        let sb = generate_singbox_config(&cfg, &sample_ctx()).unwrap();
        assert_eq!(sb.inbounds.len(), 2); // http-in + socks-in（系统代理模式无 tun）
        assert_eq!(sb.inbounds[0].listen_port, Some(65533));
        assert_eq!(sb.inbounds[1].listen_port, Some(65534));

        // outbounds: 3 mode selector + proxy selector + 1 server + direct
        assert_eq!(sb.outbounds.len(), 6);
        let proxy = sb.outbounds.iter().find(|o| o.tag == "proxy-srv1").unwrap();
        assert_eq!(proxy.outbound_type, "vless");
        assert_eq!(proxy.packet_encoding.as_deref(), Some("xudp"));
        assert_eq!(proxy.domain_resolver.as_deref(), Some("dns-local"));
        let tls = proxy.tls.as_ref().unwrap();
        assert!(tls.enabled);
        assert_eq!(tls.utls.as_ref().unwrap().fingerprint, "chrome");
        let tr = proxy.transport.as_ref().unwrap();
        assert_eq!(tr.transport_type, "ws");
        assert_eq!(tr.path.as_deref(), Some("/ws"));

        // dns: dns-local + fakeip；代理域名走 dns-local
        let dns = sb.dns.as_ref().unwrap();
        assert_eq!(dns.servers.len(), 2);
        assert_eq!(dns.servers[0].server_type, "local");
        assert_eq!(dns.final_.as_deref(), Some("dns-local"));

        // route: 首条 sniff，含 geosite rule_set
        let route = sb.route.as_ref().unwrap();
        assert_eq!(route.rules[0].action, "sniff");
        assert_eq!(route.rules[1].action, "hijack-dns");
        assert_eq!(route.rule_set.as_ref().unwrap().len(), 3);
        assert_eq!(route.final_.as_deref(), Some("direct"));

        // clash api
        let exp = sb.experimental.as_ref().unwrap();
        assert_eq!(
            exp.clash_api.as_ref().unwrap().external_controller,
            "127.0.0.1:9091"
        );
    }

    #[test]
    fn no_server_selected_errors() {
        let cfg = default_config();
        assert!(generate_singbox_config(&cfg, &sample_ctx()).is_err());
    }

    #[test]
    fn group_mode_generates_urltest() {
        let mut cfg = sample_config();
        cfg.server_groups.push(crate::config::ServerGroup {
            id: "g1".into(),
            name: "g".into(),
            url: None,
            server_ids: vec!["srv1".into()],
            subscription_server_ids: None,
            manual_server_ids: None,
            excluded_subscription_keys: None,
            created_at: None,
            updated_at: None,
        });
        cfg.selected_group_id = Some("g1".into());
        cfg.selected_server_id = None;
        let sb = generate_singbox_config(&cfg, &sample_ctx()).unwrap();
        let urltest = sb.outbounds.iter().find(|o| o.tag == "group-g1").unwrap();
        assert_eq!(urltest.outbound_type, "urltest");
        assert_eq!(
            urltest.outbounds.as_deref().unwrap(),
            &["proxy-srv1".to_string()]
        );
        let proxy_sel = sb.outbounds.iter().find(|o| o.tag == "proxy").unwrap();
        assert_eq!(proxy_sel.default.as_deref(), Some("group-g1"));
    }

    #[test]
    fn smart_mode_selections() {
        let mut cfg = sample_config();
        cfg.proxy_mode = ProxyMode::Smart;
        let sb = generate_singbox_config(&cfg, &sample_ctx()).unwrap();
        let get = |tag: &str| {
            sb.outbounds
                .iter()
                .find(|o| o.tag == tag)
                .unwrap()
                .default
                .clone()
                .unwrap()
        };
        assert_eq!(get("mode-cn"), "direct");
        assert_eq!(get("mode-non-cn"), "proxy");
        assert_eq!(get("mode-fallback"), "proxy");
    }

    #[test]
    fn ip_version_detection() {
        assert_eq!(ip_version("1.2.3.4"), 4);
        assert_eq!(ip_version("::1"), 6);
        assert_eq!(ip_version("example.com"), 0);
    }

    #[test]
    fn dns_fallback_applied_when_detection_empty() {
        let fallback: Vec<String> = FALLBACK_DNS_SERVERS.iter().map(|s| s.to_string()).collect();
        assert_eq!(apply_dns_fallback(vec![]), fallback);
        assert!(!get_system_dns_servers().is_empty());
    }

    #[test]
    fn dns_fallback_keeps_detected_servers() {
        let detected = vec!["10.0.0.1".to_string(), "8.8.8.8".to_string()];
        assert_eq!(apply_dns_fallback(detected.clone()), detected);
    }

    /// pick_intranet_dns 必须跳过 TUN 劫持地址与回环，只挑真实内网/系统 DNS。
    #[test]
    fn pick_intranet_dns_skips_tun_and_loopback() {
        let servers = vec![
            "172.19.0.2".to_string(),      // TUN 劫持地址
            "127.0.0.1".to_string(),       // 回环
            "::1".to_string(),             // IPv6 回环
            "10.126.142.129".to_string(),  // 真内网 DNS
            "10.126.142.187".to_string(),
        ];
        assert_eq!(
            pick_intranet_dns(&servers).as_deref(),
            Some("10.126.142.129"),
            "应挑出第一个非 TUN/回环的内网 DNS"
        );
        // 全是不可用地址时返回 None
        let only_tun = vec!["172.19.0.2".to_string(), "127.0.0.1".to_string()];
        assert_eq!(pick_intranet_dns(&only_tun), None);
        assert_eq!(pick_intranet_dns(&[]), None);
    }

    /// 回归：TUN 模式下直连规则 / bypassFakeIP 规则的域名，其 DNS 必须走
    /// dns-intranet（系统内网 DNS），而不是公共 DoH（dns-local），
    /// 否则 archery.mcdchina.net 这类内网域名被公共 DNS 判 NXDOMAIN 而失败。
    #[test]
    fn tun_direct_domains_resolve_via_intranet_dns() {
        let mut cfg = sample_config();
        cfg.proxy_mode_type = crate::config::ProxyModeType::Tun;
        cfg.custom_rules.push(crate::config::DomainRule {
            id: "r-intranet".into(),
            domains: vec!["archery.mcdchina.net".into()],
            action: crate::config::RuleAction::Direct,
            enabled: true,
            bypass_fake_ip: Some(true),
        });
        let sb = generate_singbox_config(&cfg, &sample_ctx()).unwrap();
        let dns = sb.dns.as_ref().unwrap();

        // 存在 dns-intranet 上游，且指向 udp 类型的系统 DNS
        let intranet = dns
            .servers
            .iter()
            .find(|s| s.tag == "dns-intranet")
            .expect("TUN 模式应生成 dns-intranet 上游");
        assert_eq!(intranet.server_type, "udp");
        assert!(intranet.server.is_some());

        // 真实解析规则的 server 指向 dns-intranet（而非 dns-local / fakeip）
        let real_rule = dns
            .rules
            .as_ref()
            .unwrap()
            .iter()
            .find(|r| {
                r.domain_suffix
                    .as_ref()
                    .map(|d| d.iter().any(|x| x == "archery.mcdchina.net"))
                    .unwrap_or(false)
            })
            .expect("应生成内网域名真实解析规则");
        assert_eq!(real_rule.server.as_deref(), Some("dns-intranet"));
    }

    /// 回归：HTTPS/SVCB 查询必须回空 NOERROR，不得落到 dns-local 下发被污染的 hint。
    /// WKWebView 会按 RFC 9460 直接连 hint IP（绕过 fakeip/域名分流）导致 TLS 失败。
    #[test]
    fn dns_https_svcb_queries_answered_empty_before_any_route() {
        for mode in [
            crate::config::ProxyModeType::SystemProxy,
            crate::config::ProxyModeType::Tun,
        ] {
            let mut cfg = sample_config();
            cfg.proxy_mode_type = mode;
            let sb = generate_singbox_config(&cfg, &sample_ctx()).unwrap();
            let rules = sb.dns.as_ref().unwrap().rules.as_ref().unwrap();

            let first = &rules[0];
            let qt = first.query_type.as_ref().expect("首条规则应限定 query_type");
            assert!(qt.iter().any(|t| t == "HTTPS") && qt.iter().any(|t| t == "SVCB"));
            assert_eq!(first.action.as_deref(), Some("predefined"));
            assert_eq!(first.rcode.as_deref(), Some("NOERROR"));
            assert!(first.server.is_none());
            assert!(first.domain.is_none() && first.domain_suffix.is_none());

            // A/AAAA 仍走 fakeip，保证客户端回退后拿到 fakeip
            let fake = rules
                .iter()
                .find(|r| {
                    r.query_type
                        .as_ref()
                        .map(|t| t.iter().any(|x| x == "AAAA"))
                        .unwrap_or(false)
                })
                .expect("A/AAAA fakeip 规则缺失");
            assert_eq!(fake.server.as_deref(), Some("fakeip"));
        }
    }

    /// 系统代理模式下 dns-local 本就是 local（系统 DNS），不应多生成 dns-intranet。
    #[test]
    fn system_proxy_mode_has_no_intranet_dns_server() {
        let cfg = sample_config(); // 默认 systemProxy
        let sb = generate_singbox_config(&cfg, &sample_ctx()).unwrap();
        let dns = sb.dns.as_ref().unwrap();
        assert!(
            !dns.servers.iter().any(|s| s.tag == "dns-intranet"),
            "系统代理模式不需要独立的 dns-intranet"
        );
    }

    /// 回归：dns-local 上游必须同时出现在 TUN 排除地址与「上游 DNS 直连」规则中。
    /// 三处取自同一份列表，避免探测失败时上游 IP 未被排除/直连，DNS 查询绕回 TUN。
    #[test]
    fn tun_dns_upstream_consistent_across_exclude_and_route() {
        let mut cfg = sample_config();
        cfg.proxy_mode_type = crate::config::ProxyModeType::Tun;
        let sb = generate_singbox_config(&cfg, &sample_ctx()).unwrap();

        let upstream = sb
            .dns
            .as_ref()
            .unwrap()
            .servers
            .iter()
            .find(|s| s.tag == "dns-local")
            .unwrap()
            .server
            .clone()
            .unwrap();
        let expected = if upstream.contains(':') {
            format!("{}/128", upstream)
        } else {
            format!("{}/32", upstream)
        };

        let tun = sb
            .inbounds
            .iter()
            .find(|i| i.inbound_type == "tun")
            .unwrap();
        let exclude = tun.route_exclude_address.as_ref().unwrap();
        assert!(
            exclude.contains(&expected),
            "TUN route_exclude_address 缺少上游 DNS {}: {:?}",
            expected,
            exclude
        );

        let route = sb.route.as_ref().unwrap();
        let covered = route.rules.iter().any(|r| {
            r.outbound.as_deref() == Some("direct")
                && r.ip_cidr
                    .as_ref()
                    .map(|v| v.contains(&expected))
                    .unwrap_or(false)
        });
        assert!(covered, "缺少上游 DNS {} 的直连路由规则", expected);
    }

    /// 回归：私有段不得吞掉 fakeip 的 IPv6 地址（历史坑是 fc00::/7 ⊇ fc00::/18）。
    /// 断言的是不变量而非字面量——任何 direct 的 ip_cidr 规则都不能覆盖 fakeip v6 段内
    /// 地址，否则 TUN 模式下 IPv6-first 的连接会被判成私有地址直连、拨不可路由的 ULA；
    /// 同时内网 ULA（fd00::/8）直连能力必须保留。
    #[test]
    fn private_ip_direct_rule_must_not_swallow_fakeip_v6() {
        let mut cfg = sample_config();
        cfg.proxy_mode_type = crate::config::ProxyModeType::Tun;
        let sb = generate_singbox_config(&cfg, &sample_ctx()).unwrap();

        let inet6 = sb
            .dns
            .as_ref()
            .unwrap()
            .servers
            .iter()
            .find(|s| s.server_type == "fakeip")
            .and_then(|s| s.inet6_range.clone())
            .expect("fakeip inet6_range 缺失");
        assert_eq!(inet6, "fc00::/18");

        let direct_cidrs: Vec<String> = sb
            .route
            .as_ref()
            .unwrap()
            .rules
            .iter()
            .filter(|r| r.outbound.as_deref() == Some("direct"))
            .flat_map(|r| r.ip_cidr.clone().unwrap_or_default())
            .collect();

        assert!(
            !direct_cidrs
                .iter()
                .any(|c| cidr6_contains(c, FAKEIP_V6_PROBE)),
            "direct ip_cidr 覆盖了 fakeip IPv6 地址，TUN 下会被吞成直连：{:?}",
            direct_cidrs
        );
        assert!(
            direct_cidrs.iter().any(|c| cidr6_contains(c, ULA_PROBE)),
            "私有段应保留 fd00::/8 内网 ULA 直连：{:?}",
            direct_cidrs
        );
    }

    const FAKEIP_V6_PROBE: Ipv6Addr = Ipv6Addr::new(0xfc00, 0, 0, 0, 0, 0, 0, 1);
    const ULA_PROBE: Ipv6Addr = Ipv6Addr::new(0xfd12, 0, 0, 0, 0, 0, 0, 1);

    /// IPv6 CIDR 是否包含给定地址；非 IPv6 写法（如 10.0.0.0/8）一律不匹配。
    fn cidr6_contains(cidr: &str, ip: Ipv6Addr) -> bool {
        let (net, prefix) = match cidr.split_once('/') {
            Some((n, p)) => (n, p.parse::<u32>().unwrap_or(128)),
            None => (cidr, 128),
        };
        let Ok(net) = net.parse::<Ipv6Addr>() else {
            return false;
        };
        let mask = if prefix == 0 {
            0
        } else {
            u128::MAX << (128 - prefix)
        };
        u128::from(net) & mask == u128::from(ip) & mask
    }
}
