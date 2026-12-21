//! ProxyManager 移植（对应 `src/main/services/ProxyManager.ts` 的核心流程）。
//!
//! 已移植：
//! - sing-box 配置生成 + 写入（systemProxy / TUN 模式，见 singbox.rs）
//! - 进程启动 / 停止 / 重启（含重试、健康检查、自动重启冷却）
//! - TUN 模式：经 PrivilegedSupervisor 单次授权、常驻守护进程接管（见 supervisor.rs）
//! - macOS TUN DNS 接管与恢复（见 dns.rs）
//! - 状态查询与事件推送
//! - Clash API 模式 selector 设置与校验（见 clash.rs）
//! - sing-box 日志流式解析并推送前端（见 logs.rs）

use crate::config::{self, UserConfig};
use crate::clash;
#[cfg(target_os = "macos")]
use crate::dns;
#[cfg(target_os = "windows")]
use std::os::windows::process::CommandExt;
use crate::logs::{self, LogLevel, SharedLogManager};
use crate::singbox::{self, GenContext};
use crate::supervisor::{self, PrivilegedSupervisor};
use chrono::Utc;
use serde::Serialize;
use serde_json::Value;
use std::path::PathBuf;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, Manager};
use tokio::process::{Child, Command};

const HEALTH_CHECK_INTERVAL: Duration = Duration::from_secs(30);
const MAX_RESTART_COUNT: u32 = 3;
const RESTART_COOLDOWN: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, Serialize)]
pub struct ProxyStatusPayload {
    pub running: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start_time: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub uptime_secs: Option<u64>,
}

#[derive(Debug, Clone, Serialize)]
struct StartedPayload {
    pid: u32,
    timestamp: String,
}

#[derive(Debug, Clone, Serialize)]
struct StoppedPayload {
    timestamp: String,
}

#[derive(Debug, Clone, Serialize)]
struct ErrorPayload {
    error: String,
    timestamp: String,
}

fn now_iso() -> String {
    Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

pub struct ProxyManager {
    direct_child: Option<Child>,
    supervisor: Option<PrivilegedSupervisor>,
    logs: SharedLogManager,
    pid: Option<u32>,
    start_instant: Option<Instant>,
    start_time_iso: Option<String>,
    restart_count: u32,
    last_restart: Option<Instant>,
    last_config: Option<UserConfig>,
}

impl ProxyManager {
    pub fn new(logs: SharedLogManager) -> Self {
        ProxyManager {
            direct_child: None,
            supervisor: None,
            logs,
            pid: None,
            start_instant: None,
            start_time_iso: None,
            restart_count: 0,
            last_restart: None,
            last_config: None,
        }
    }

    pub fn is_running(&mut self) -> bool {
        if let Some(sup) = &self.supervisor {
            return sup.singbox_pid().is_some();
        }
        match &mut self.direct_child {
            Some(child) => match child.try_wait() {
                Ok(None) => true,
                _ => false,
            },
            None => false,
        }
    }

    /// 当前是否为 TUN 模式（supervisor 接管）
    pub fn is_tun(&self) -> bool {
        self.supervisor.is_some()
    }

    pub fn status(&mut self) -> ProxyStatusPayload {
        let running = self.is_running();
        ProxyStatusPayload {
            running,
            pid: if running { self.pid } else { None },
            start_time: if running {
                self.start_time_iso.clone()
            } else {
                None
            },
            uptime_secs: if running {
                self.start_instant.map(|t| t.elapsed().as_secs())
            } else {
                None
            },
        }
    }

    /// 启动代理（systemProxy 模式）
    pub async fn start(&mut self, app: &AppHandle, cfg: &UserConfig) -> Result<(), String> {
        self.start_with_reset(app, cfg, true).await
    }

    /// start 的内部实现；reset_count=false 时供自动重启使用（不重置计数）
    async fn start_with_reset(
        &mut self,
        app: &AppHandle,
        cfg: &UserConfig,
        reset_count: bool,
    ) -> Result<(), String> {
        if self.is_running() {
            self.stop(app).await?;
        }
        // 任何启动路径（手动启动／关掉再开／自动重启／配置变更重启）都必须清除
        // sing-box 的 selector 持久化缓存：cache.db 会覆盖 singbox_config.json 的
        // default，导致 UI 显示 A 节点、实际却连缓存里的旧节点（如失效的 aws 节点）。
        // 旧进程已在此 stop，此时删除缓存才能让本次生成的 default 生效。
        clear_selector_cache().await;
        if reset_count {
            // 手动启动重置重启计数（与 TS 一致）
            self.reset_restart_count();
        }

        // 选中校验
        validate_selection(cfg)?;

        let tun = cfg.proxy_mode_type.to_string().to_lowercase() != "systemproxy";
        let ctx = gen_context(app)?;
        let sb_config = singbox::generate_singbox_config(cfg, &ctx)?;
        let config_path = ctx.user_data_dir.join("singbox_config.json");
        if let Some(dir) = config_path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| format!("创建配置目录失败: {}", e))?;
        }
        let content = serde_json::to_string_pretty(&sb_config)
            .map_err(|e| format!("序列化 sing-box 配置失败: {}", e))?;
        std::fs::write(&config_path, content).map_err(|e| format!("写入 sing-box 配置失败: {}", e))?;

        let singbox = resolve_singbox_path(app)?;
        if !singbox.exists() {
            return Err(format!("找不到 sing-box 可执行文件: {}", singbox.display()));
        }

        #[cfg(target_os = "macos")]
        if tun {
            prepare_mac_tun_dns(&self.logs);
        }

        #[cfg(target_os = "macos")]
        if tun {
            setup_mac_tun_dns(&sb_config, &self.logs);
        }

        if tun {
            if let Err(e) = self.start_tun(app, &ctx, &singbox).await {
                self.add_log(LogLevel::Error, &format!("TUN 模式启动失败: {}", e));
                return Err(e);
            }
        } else {
            let mut child = spawn_with_retry(&singbox, &config_path).await?;
            // 转发 stdout/stderr：解析后写入日志管理器并推送前端
            Self::forward_logs(&mut child, self.logs.clone(), app);

            self.pid = child.id();
            self.direct_child = Some(child);
            self.supervisor = None;
        }
        self.start_instant = Some(Instant::now());
        self.start_time_iso = Some(now_iso());
        self.last_config = Some(cfg.clone());

        let _ = app.emit(
            "event:proxyStarted",
            StartedPayload {
                pid: self.pid.unwrap_or(0),
                timestamp: now_iso(),
            },
        );

        // Clash API 就绪后设置初始模式 selector（异步，不阻塞启动返回）
        let mode = cfg.proxy_mode.clone();
        let logs = self.logs.clone();
        let probe_cfg = cfg.clone();
        let probe_app = app.clone();
        tokio::spawn(async move {
            if clash::wait_for_api(Duration::from_secs(10)).await {
                if let Err(e) = clash::update_mode_selectors(&mode).await {
                    if let Ok(mut m) = logs.lock() {
                        m.add_log(LogLevel::Warn, &format!("初始化模式选择器失败: {}", e), "proxy");
                    }
                }
                // 启动即探测：确认当前选中的出站真的能出网
                probe_selected_outbound(&probe_app, &logs, &probe_cfg).await;
            } else if let Ok(mut m) = logs.lock() {
                m.add_log(LogLevel::Warn, "Clash API 在 10s 内未就绪", "proxy");
            }
        });
        Ok(())
    }

    /// TUN 模式：通过特权守护进程启动（单次授权复用）
    async fn start_tun(
        &mut self,
        app: &AppHandle,
        ctx: &GenContext,
        singbox: &std::path::Path,
    ) -> Result<(), String> {
        let pid_file = ctx.user_data_dir.join("singbox.pid");
        let mut sup = PrivilegedSupervisor::new(
            singbox.to_path_buf(),
            ctx.user_data_dir.join("singbox_config.json"),
            ctx.user_data_dir.clone(),
            pid_file,
        );
        if !sup.ensure_started().await? {
            let msg = "特权守护进程未能启动：管理员授权被取消，或授权后守护进程未在超时内就绪";
            self.add_log(LogLevel::Error, msg);
            return Err(msg.to_string());
        }
        self.add_log(LogLevel::Info, "特权守护进程已就绪");
        sup.send_command(supervisor::CMD_START)?;
        let pid = match sup.wait_for_singbox_pid(Duration::from_secs(10)).await {
            Some(pid) => pid,
            None => {
                let msg = "sing-box 未能启动（10s 内未生成 PID 文件），详见 flowz_supervisor.log";
                self.add_log(LogLevel::Error, msg);
                return Err(msg.to_string());
            }
        };
        self.add_log(
            LogLevel::Info,
            &format!("TUN 模式启动完成，sing-box PID={}", pid),
        );
        self.pid = Some(pid);
        self.direct_child = None;
        self.supervisor = Some(sup);
        // TUN 模式下 sing-box 日志写在文件里，跟随文件推送给前端实时日志
        Self::follow_singbox_log(app, self.logs.clone(), &ctx.user_data_dir);
        Ok(())
    }

    pub async fn stop(&mut self, app: &AppHandle) -> Result<(), String> {
        #[cfg(target_os = "macos")]
        {
            dns::reset_mac_dns_cache();
            if let Err(e) = dns::set_system_dns_servers(&[]) {
                self.add_log(LogLevel::Warn, &format!("恢复 macOS 系统 DNS 失败: {}", e));
            } else {
                self.add_log(LogLevel::Info, "macOS 系统 DNS 已恢复 DHCP");
            }
        }
        if let Some(sup) = &mut self.supervisor {
            // TUN 模式：守护进程负责停止（supervisor 脚本内 SIGTERM→SIGKILL）
            let _ = sup.send_command(supervisor::CMD_STOP);
            self.supervisor = None;
        }
        if let Some(mut child) = self.direct_child.take() {
            // 先 SIGTERM，5 秒后仍未退出则 SIGKILL（与 TS 的 stopSingBoxProcess 一致）
            // Windows 无 SIGTERM（Node 的 kill('SIGTERM') 本来也是强制终止），直接走超时 kill
            #[cfg(unix)]
            if let Some(pid) = self.pid {
                unsafe {
                    libc::kill(pid as i32, libc::SIGTERM);
                }
            }
            let exited = wait_for_exit(&mut child, Duration::from_secs(5)).await;
            if !exited {
                let _ = child.kill().await;
                let _ = child.wait().await;
            }
        }
        self.pid = None;
        self.start_instant = None;
        self.start_time_iso = None;
        // 清空 last_config：手动停止后健康检查 tick 不再把"未运行"当作进程崩溃而自动重启
        self.last_config = None;
        let _ = app.emit(
            "event:proxyStopped",
            StoppedPayload {
                timestamp: now_iso(),
            },
        );
        Ok(())
    }

    /// App 退出前调用：停止代理并退出特权守护进程
    pub async fn shutdown(&mut self, app: &AppHandle) -> Result<(), String> {
        // 先取出 supervisor：stop() 会将其置 None，若不先取出，
        // 下方等待 sing-box 真正退出的 shutdown 会被跳过，退出后 sing-box 仍在运行
        let mut sup = self.supervisor.take();
        self.stop(app).await?;
        if let Some(sup) = sup.as_mut() {
            // quit 流程会停止 sing-box 并等待守护进程退出（内含 SIGTERM→SIGKILL）
            let _ = sup.shutdown().await;
        }
        Ok(())
    }

    /// 判断是否可以热切换（对应 TS canHotReload）。
    /// 仅当 proxyMode / selectedServerId / selectedGroupId 之外的字段未变时为 true。
    /// 用于 save_config 路径：能热切就热切，否则回退到完整重启。
    pub fn can_hot_reload(&self, new_config: &UserConfig) -> bool {
        let Some(current) = &self.last_config else {
            return false;
        };
        config_fingerprint(current) == config_fingerprint(new_config)
    }

    /// 运行时热切换（对应 hotReloadConfig）：只切换了服务器/代理模式时走
    /// Clash API，成功则无需重启；失败返回 false 由调用方回退到重启。
    pub async fn hot_reload_config(
        &mut self,
        app: &AppHandle,
        new_config: &UserConfig,
    ) -> bool {
        let current = match &self.last_config {
            Some(c) => c.clone(),
            None => return false,
        };
        let mode_changed = current.proxy_mode != new_config.proxy_mode;
        let current_target = singbox::get_proxy_target_tag(&current);
        let new_target = singbox::get_proxy_target_tag(new_config);
        let target_changed = current_target != new_target;

        self.add_log(
            LogLevel::Info,
            &format!(
                "热更新: modeChanged={} ({}→{}), proxyTarget={}→{}",
                mode_changed, current.proxy_mode, new_config.proxy_mode, current_target, new_target
            ),
        );

        let mut verify: Vec<(String, String)> = Vec::new();
        let result: Result<(), String> = async {
            if target_changed {
                // 先验证目标在运行配置中存在，避免 sing-box 报 not found
                match clash::get_selector("proxy").await {
                    Ok(Some(_)) => {
                        // selector 存在，尝试切换
                        if let Err(e) = clash::set_selector("proxy", &new_target).await {
                            // 404 表示目标不存在，直接回退重启，不打吓人日志
                            if e.contains("404") || e.contains("not found") {
                                return Err("目标节点不在运行配置中，需重启".to_string());
                            }
                            return Err(e);
                        }
                        verify.push(("proxy".to_string(), new_target.clone()));
                    }
                    _ => {
                        return Err("proxy selector 不存在，需重启".to_string());
                    }
                }
            }
            if mode_changed {
                clash::update_mode_selectors(&new_config.proxy_mode).await?;
                let (cn, non_cn, fallback) = clash::mode_selections(&new_config.proxy_mode);
                verify.push(("mode-cn".to_string(), cn.to_string()));
                verify.push(("mode-non-cn".to_string(), non_cn.to_string()));
                verify.push(("mode-fallback".to_string(), fallback.to_string()));
            }
            if !verify.is_empty() {
                let refs: Vec<(&str, &str)> = verify
                    .iter()
                    .map(|(a, b)| (a.as_str(), b.as_str()))
                    .collect();
                clash::verify_selectors(&refs).await?;
            }
            Ok(())
        }
        .await;

        if let Err(e) = result {
            self.add_log(
                LogLevel::Warn,
                &format!("运行时代理配置切换失败: {}，将回退到重启", e),
            );
            return false;
        }

        // 目标切换成功后异步探测新节点可用性（不阻塞）
        if target_changed {
            let target = new_target.clone();
            let logs = self.logs.clone();
            tokio::spawn(async move {
                match clash::probe_delay(&target, 5000).await {
                    Some(ms) => {
                        if let Ok(mut m) = logs.lock() {
                            m.add_log(LogLevel::Info, &format!("节点 {} 探测成功，延迟 {}ms", target, ms), "proxy");
                        }
                    }
                    None => {
                        if let Ok(mut m) = logs.lock() {
                            m.add_log(LogLevel::Warn, &format!("节点 {} 切换成功但探测不可达，请检查节点状态", target), "proxy");
                        }
                    }
                }
            });
        }

        // 写入磁盘（持久化，下次启动用）
        let ctx = match gen_context(app) {
            Ok(c) => c,
            Err(_) => return false,
        };
        match singbox::generate_singbox_config(new_config, &ctx) {
            Ok(sb) => {
                let path = ctx.user_data_dir.join("singbox_config.json");
                if serde_json::to_string_pretty(&sb)
                    .ok()
                    .map(|content| std::fs::write(&path, content).is_ok())
                    != Some(true)
                {
                    return false;
                }
            }
            Err(_) => return false,
        }

        self.last_config = Some(new_config.clone());
        self.add_log(LogLevel::Info, "运行时代理配置切换成功，无需重启代理");
        true
    }

    /// 切换服务器：先热更新，失败回退到重启（对应 SERVER_SWITCH 的热更新路径）
    pub async fn switch_server(
        &mut self,
        app: &AppHandle,
        server_id: &str,
    ) -> Result<(), String> {
        let mut cfg = crate::config::load_config()?;
        cfg.selected_server_id = Some(server_id.to_string());
        cfg.selected_group_id = None;
        crate::config::validate_config(&mut cfg)?;
        crate::config::save_config(&cfg)?;
        // 通知前端配置已变更（托盘切换）
        let _ = app.emit("event:configChanged", serde_json::json!({ "newValue": cfg }));

        // 代理未运行时只保存配置，不自动启动
        if !self.is_running() {
            return Ok(());
        }
        if self.hot_reload_config(app, &cfg).await {
            let _ = app.emit("event:proxyStarted", StartedPayload { pid: self.pid.unwrap_or(0), timestamp: now_iso() });
            return Ok(());
        }
        // 热更新失败 → 重启（代理原本就在运行）
        self.restart(app, &cfg).await
    }

    fn add_log(&self, level: LogLevel, message: &str) {
        if let Ok(mut m) = self.logs.lock() {
            m.add_log(level, message, "proxy");
        }
    }
}

/// macOS TUN 启动前准备：清理残留的 TUN DNS，缓存原始 DNS（仅 macOS）
#[cfg(target_os = "macos")]
fn prepare_mac_tun_dns(logs: &SharedLogManager) {
    let log = |level: LogLevel, msg: &str| {
        if let Ok(mut m) = logs.lock() {
            m.add_log(level, msg, "proxy");
        }
    };
    // 用原始值判断（read_mac_dns_servers 会过滤掉 TUN 地址，无法用于残留检测）
    let current = dns::read_mac_dns_servers_raw();
    if !current.is_empty() && current.iter().all(|ip| dns::is_tun_internal_address(ip)) {
        log(LogLevel::Warn, "检测到系统 DNS 残留 TUN 地址，正在恢复 DHCP");
        if let Err(e) = dns::set_system_dns_servers(&[]) {
            log(LogLevel::Warn, &format!("恢复 DHCP 失败: {}", e));
        }
        dns::reset_mac_dns_cache();
    }
    // 触发缓存：后续配置生成使用原始系统 DNS
    let _ = dns::get_system_dns_servers();
}

/// macOS TUN 启动后：系统 DNS 指向 TUN 劫持地址（仅 macOS）
#[cfg(target_os = "macos")]
fn setup_mac_tun_dns(sb_config: &crate::singbox::SingBoxConfig, logs: &SharedLogManager) {
    let log = |level: LogLevel, msg: &str| {
        if let Ok(mut m) = logs.lock() {
            m.add_log(level, msg, "proxy");
        }
    };
    let addresses: Vec<String> = sb_config
        .inbounds
        .iter()
        .find(|i| i.inbound_type == "tun")
        .and_then(|tun| tun.address.clone())
        .unwrap_or_else(|| {
            vec![
                "172.19.0.1/30".to_string(),
                "fdfe:dcba:9876::1/126".to_string(),
            ]
        });
    let dns_addrs = dns::get_tun_dns_addresses(&addresses);
    if dns_addrs.is_empty() {
        log(LogLevel::Warn, "无法推导 TUN DNS 劫持地址，跳过系统 DNS 设置");
        return;
    }
    match dns::set_system_dns_servers(&dns_addrs) {
        Ok(()) => log(
            LogLevel::Info,
            &format!("macOS 系统 DNS 已指向 TUN 劫持地址: {}", dns_addrs.join(", ")),
        ),
        Err(e) => log(LogLevel::Warn, &format!("设置 macOS TUN DNS 失败: {}", e)),
    }
}

/// 清除 sing-box 的 selector 缓存文件。
///
/// `experimental.cache_file`（%APPDATA%/FlowZ/cache.db）会持久化 selector 的
/// 选中状态，重启时该状态优先于 singbox_config.json 里的 `default`。结果为
/// 用户在 UI 切换分组/节点后，内核仍按缓存里的旧选择连接，切换看起来"失效"。
/// 在重启流程中（旧进程已 stop）删除缓存，使新配置的 default 生效。
///
/// TUN 模式下 `stop()` 只向守护进程异步下发 CMD_STOP，sing-box 真正退出并释放
/// 文件句柄需要一点时间（脚本内 kill + 500ms），因此采用短间隔重试删除，
/// 直到文件不再存在或超时。删除失败不阻断重启，仅静默跳过。
async fn clear_selector_cache() {
    let dir = match config::user_data_dir() {
        Ok(d) => d,
        Err(_) => return,
    };
    let candidates = ["cache.db", "cache-direct.db"];
    for _ in 0..20 {
        let mut remaining = false;
        for name in &candidates {
            let path = dir.join(name);
            if path.exists() && std::fs::remove_file(&path).is_err() {
                remaining = true;
            }
        }
        if !remaining {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

impl ProxyManager {
    pub async fn restart(&mut self, app: &AppHandle, cfg: &UserConfig) -> Result<(), String> {
        let _ = app.emit("event:proxyRestarting", serde_json::json!({}));
        // clear_selector_cache 已统一收敛到 start_with_reset()，覆盖所有启动路径，
        // 此处不再重复清理（restart 最终也会走 start_with_reset）。
        self.stop(app).await?;
        self.start(app, cfg).await
    }

    fn reset_restart_count(&mut self) {
        self.restart_count = 0;
        self.last_restart = None;
    }

    fn should_auto_restart(&mut self) -> bool {
        let now = Instant::now();
        if let Some(last) = self.last_restart {
            if now.duration_since(last) > RESTART_COOLDOWN {
                self.restart_count = 0;
            }
        }
        if self.restart_count >= MAX_RESTART_COUNT {
            return false;
        }
        self.restart_count += 1;
        self.last_restart = Some(now);
        true
    }

    /// 健康检查 tick：由后台任务每 30s 调用一次（持有 State 锁）。
    /// 返回 true 表示发生了自动重启。
    pub async fn tick(&mut self, app: &AppHandle) -> bool {
        let alive = self.is_running();
        if alive || self.last_config.is_none() {
            return false;
        }
        // 进程意外退出
        if self.should_auto_restart() {
            let _ = app.emit("event:proxyRestarting", serde_json::json!({}));
            if let Some(cfg) = self.last_config.clone() {
                // 重启时不重置计数（与 TS 的 isRestarting 语义一致）
                match self.start_with_reset(app, &cfg, false).await {
                    Ok(_) => return true,
                    Err(e) => {
                        let _ = app.emit(
                            "event:proxyError",
                            ErrorPayload {
                                error: format!("自动重启失败: {}", e),
                                timestamp: now_iso(),
                            },
                        );
                    }
                }
            }
        } else {
            let _ = app.emit(
                "event:proxyStopped",
                StoppedPayload {
                    timestamp: now_iso(),
                },
            );
            self.pid = None;
            self.start_instant = None;
            self.start_time_iso = None;
        }
        false
    }
}

/// 计算用于判断是否需要重启的"静态指纹"（对应 TS buildHotReloadFingerprint）。
/// 仅比较会影响运行中出站的内容：
/// - 排除 proxyMode / selectedServerId / selectedGroupId（由运行时 Clash API 热切换处理）
/// - 排除 serverGroups 结构本身（仅当前生效分组的成员列表参与比较）
/// - 排除 server 上派生的 groupId（已由生效分组成员覆盖）
/// - 排除 autoStart / autoConnect / minimizeToTray / autoCheckUpdate / autoSelect
///   （非运行时偏好，由各服务自行处理，改变不应触发代理重启）
fn config_fingerprint(cfg: &UserConfig) -> Value {
    let active_group_members: Vec<String> = cfg
        .selected_group_id
        .as_ref()
        .and_then(|gid| cfg.server_groups.iter().find(|g| &g.id == gid))
        .map(|g| g.server_ids.clone())
        .unwrap_or_default();

    let mut v = serde_json::to_value(cfg).unwrap_or(Value::Null);
    if let Some(obj) = v.as_object_mut() {
        // 运行时可切换字段：固定为常量参与比较，等价于排除
        obj.insert("proxyMode".to_string(), Value::String("smart".to_string()));
        obj.remove("selectedServerId");
        obj.remove("selectedGroupId");
        // 分组结构不影响运行时（仅生效分组成员影响）
        obj.insert(
            "serverGroups".to_string(),
            Value::Array(Vec::new()),
        );
        obj.insert(
            "activeGroupMemberIds".to_string(),
            serde_json::to_value(&active_group_members).unwrap_or(Value::Null),
        );
        // servers: 排除派生字段 groupId
        if let Some(servers) = obj.get_mut("servers").and_then(|s| s.as_array_mut()) {
            for s in servers {
                if let Some(so) = s.as_object_mut() {
                    so.remove("groupId");
                }
            }
        }
        // 非运行时偏好：改变不应触发代理重启
        obj.remove("autoStart");
        obj.remove("autoConnect");
        obj.remove("minimizeToTray");
        obj.remove("autoCheckUpdate");
        // autoSelect 由 AutoSelectService 独立更新，不影响 sing-box 配置
        obj.remove("autoSelect");
    }
    v
}

/// 选中校验（与 TS start() 的 hasActive 检查一致）
pub(crate) fn validate_selection(cfg: &UserConfig) -> Result<(), String> {
    let has_active = cfg.selected_server_id.is_some()
        || cfg.selected_group_id.as_ref().map(|gid| {
            cfg.server_groups
                .iter()
                .any(|g| &g.id == gid && !g.server_ids.is_empty())
        }).unwrap_or(false);
    if !has_active {
        return Err("No server selected".to_string());
    }
    if let Some(ref gid) = cfg.selected_group_id {
        let group = cfg.server_groups.iter().find(|g| &g.id == gid);
        let valid = group
            .map(|g| {
                g.server_ids
                    .iter()
                    .filter(|id| cfg.servers.iter().any(|s| &s.id == *id))
                    .count()
            })
            .unwrap_or(0);
        if group.is_none() || valid == 0 {
            return Err("Selected group has no valid servers".to_string());
        }
    } else if let Some(ref sid) = cfg.selected_server_id {
        if !cfg.servers.iter().any(|s| &s.id == sid) {
            return Err("Selected server not found".to_string());
        }
    }
    Ok(())
}

fn gen_context(app: &AppHandle) -> Result<GenContext, String> {
    let user_data_dir = config::user_data_dir()?;
    // .srs 数据目录：环境变量 > Tauri resource dir（bundle-resources/data 优先） > 开发期相对路径
    let data_dir = if let Ok(p) = std::env::var("FLOWZ_DATA_DIR") {
        PathBuf::from(p)
    } else if let Ok(res) = app.path().resource_dir() {
        // 优先 staging 布局：bundle-resources/data/
        let staged = res.join("bundle-resources").join("data");
        if staged.exists() {
            staged
        } else {
            let cand = res.join("data");
            if cand.exists() {
                cand
            } else {
                PathBuf::from("resources/data")
            }
        }
    } else {
        PathBuf::from("resources/data")
    };
    Ok(GenContext {
        user_data_dir,
        data_dir,
    })
}

/// 启动前（无 AppHandle 时）的 sing-box 路径解析：环境变量优先，否则开发期布局
pub fn resolve_singbox_path_early() -> PathBuf {
    if let Ok(p) = std::env::var("FLOWZ_SINGBOX_PATH") {
        return PathBuf::from(p);
    }
    let filename = if cfg!(target_os = "windows") {
        "sing-box.exe"
    } else {
        "sing-box"
    };
    #[cfg(target_os = "windows")]
    let dev = PathBuf::from("resources/win").join(filename);
    #[cfg(target_os = "macos")]
    let dev = PathBuf::from("resources/mac-arm64").join(filename);
    #[cfg(target_os = "linux")]
    let dev = PathBuf::from("resources/linux-x64").join(filename);
    #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
    let dev = PathBuf::from("resources").join(filename);
    dev
}

pub(crate) fn resolve_singbox_path(app: &AppHandle) -> Result<PathBuf, String> {
    if let Ok(p) = std::env::var("FLOWZ_SINGBOX_PATH") {
        return Ok(PathBuf::from(p));
    }
    let filename = if cfg!(target_os = "windows") {
        "sing-box.exe"
    } else {
        "sing-box"
    };
    // Tauri 打包后的 resource 目录：优先 staging 布局（bundle-resources/），
    // 兼容 resources/<platform>/ 布局
    if let Ok(res) = app.path().resource_dir() {
        let staged = res.join("bundle-resources").join(filename);
        if staged.exists() {
            return Ok(staged);
        }
        #[cfg(target_os = "windows")]
        let cand = res.join("win").join(filename);
        #[cfg(target_os = "macos")]
        let cand = res.join("mac").join(filename);
        #[cfg(target_os = "linux")]
        let cand = res.join("linux").join(filename);
        #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
        let cand = res.join(filename);
        if cand.exists() {
            return Ok(cand);
        }
    }
    // 开发期：仓库 resources/<platform>/ 布局
    #[cfg(target_os = "windows")]
    let dev = PathBuf::from("resources/win").join(filename);
    #[cfg(target_os = "macos")]
    let dev = PathBuf::from("resources/mac-arm64").join(filename);
    #[cfg(target_os = "linux")]
    let dev = PathBuf::from("resources/linux-x64").join(filename);
    #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
    let dev = PathBuf::from("resources").join(filename);
    Ok(dev)
}

fn is_retryable(msg: &str) -> bool {
    let m = msg.to_lowercase();
    for pat in [
        "找不到",
        "权限",
        "permission",
        "enoent",
        "eacces",
        "eperm",
        "配置文件格式错误",
        "invalid config",
        "关机",
    ] {
        if m.contains(pat) {
            return false;
        }
    }
    true
}

async fn spawn_with_retry(singbox: &PathBuf, config_path: &PathBuf) -> Result<Child, String> {
    let mut last_err = String::new();
    // 最多 3 次尝试（首试 + 2 次重试），延迟 2s、4s（与 TS exponentialBackoff 一致）
    for (attempt, delay) in [(0, 0), (1, 2), (2, 4)] {
        if delay > 0 {
            tokio::time::sleep(Duration::from_secs(delay)).await;
        }
        match spawn_singbox(singbox, config_path).await {
            Ok(child) => return Ok(child),
            Err(e) => {
                last_err = e.clone();
                if attempt >= 2 || !is_retryable(&e) {
                    return Err(e);
                }
            }
        }
    }
    Err(last_err)
}

async fn spawn_singbox(singbox: &PathBuf, config_path: &PathBuf) -> Result<Child, String> {
    // 关机中无法创建进程，直接放弃（否则会弹出 0xc0000142 错误框）
    if crate::platform::system_is_shutting_down() {
        return Err("系统正在关机，跳过启动 sing-box".to_string());
    }
    let mut cmd = Command::new(singbox);
    cmd.arg("run")
        .arg("-c")
        .arg(config_path)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    // Windows 下不弹控制台窗口（CREATE_NO_WINDOW = 0x08000000）
    #[cfg(target_os = "windows")]
    cmd.creation_flags(0x08000000);
    cmd.spawn()
        .map_err(|e| format!("启动 sing-box 失败: {}", e))
}

/// 启动后探测「当前实际生效的出站」能否真正出网。
///
/// 只确认 sing-box 进程在跑是不够的：节点不可用时进程状态依然正常，
/// 界面照样显示「已连接」，但所有流量都出不去（策略组内节点全部失败时尤其如此）。
/// 这里用 Clash API 的延迟测试接口，让 sing-box 自己经该出站访问一次 generate_204，
/// 结果写进实时日志并广播事件；失败时给出可操作的原因。
async fn probe_selected_outbound(
    app: &AppHandle,
    logs: &SharedLogManager,
    cfg: &crate::config::UserConfig,
) {
    let emit_log = |level: LogLevel, msg: &str| {
        let entry = logs
            .lock()
            .map(|mut m| m.add_log(level, msg, "proxy"))
            .ok()
            .flatten();
        if let Some(entry) = entry {
            let _ = app.emit("event:logReceived", &entry);
        }
    };

    if matches!(cfg.proxy_mode, crate::config::ProxyMode::Direct) {
        emit_log(LogLevel::Info, "直连模式下跳过节点可用性探测");
        return;
    }

    // 实际生效的出站：优先取运行时的 proxy selector，取不到再按配置推算
    let tag = match clash::get_selector("proxy").await {
        Ok(Some(t)) if !t.is_empty() => t,
        _ => singbox::get_proxy_target_tag(cfg),
    };
    let via_group = tag.starts_with("group-");

    // 稍等再探测：启动瞬间 sing-box 自己的策略组健康检查正在跑（成员全部不可用时尤其占时），
    // 过早探测会被干扰出现误报；随后最多探测 3 次，尽量排除偶发失败
    tokio::time::sleep(Duration::from_secs(8)).await;
    let mut delay = None;
    for attempt in 0..3 {
        if let Some(ms) = clash::probe_delay(&tag, 8000).await {
            delay = Some(ms);
            break;
        }
        if attempt < 2 {
            tokio::time::sleep(Duration::from_secs(3)).await;
        }
    }

    match delay {
        Some(ms) => {
            let msg = format!(
                "节点探测通过：{}{}，延迟 {} ms",
                tag,
                if via_group { "（策略组，组内已有可用节点）" } else { "" },
                ms
            );
            emit_log(LogLevel::Info, &msg);
            let _ = app.emit(
                "event:proxyProbe",
                serde_json::json!({ "ok": true, "tag": tag, "delay": ms, "message": msg }),
            );
        }
        None => {
            let msg = if via_group {
                format!(
                    "节点探测失败：策略组 {} 内没有可用节点，境外流量无法出网。请在节点页把可用节点加入该分组，或直接选择单个可用节点。",
                    tag
                )
            } else {
                format!(
                    "节点探测失败：{} 无法出网（多次探测均未成功访问 generate_204），当前流量都会受影响，请更换节点或检查该服务器。",
                    tag
                )
            };
            emit_log(LogLevel::Error, &msg);
            let _ = app.emit(
                "event:proxyProbe",
                serde_json::json!({ "ok": false, "tag": tag, "message": msg }),
            );
        }
    }
}

/// 排空子进程的 stdout/stderr，防止管道写满阻塞
impl ProxyManager {
    /// TUN 模式日志跟随：sing-box 由提权守护进程启动，stdout 抓不到，
    /// 它把日志写进 singbox.log（见 generate_log_config）。这里跟随该文件，
    /// 复用与非 TUN 模式完全相同的日志管线，保证前端实时日志在 TUN 模式下也有内容。
    fn follow_singbox_log(app: &AppHandle, logs: SharedLogManager, user_data_dir: &std::path::Path) {
        use std::io::{Read, Seek, SeekFrom};
        static FOLLOWING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        if FOLLOWING.swap(true, std::sync::atomic::Ordering::SeqCst) {
            return; // 每个进程只跟随一次
        }
        let path = user_data_dir.join("singbox.log");
        let app = app.clone();
        tokio::spawn(async move {
            let mut pipeline = logs::LogPipeline::new();
            let mut pos = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
            loop {
                if let Ok(meta) = std::fs::metadata(&path) {
                    let len = meta.len();
                    if len < pos {
                        pos = 0; // 文件被截断（sing-box 重新打开日志）
                    }
                    if len > pos {
                        // 积压过多时只取尾部，避免长时间占用
                        if len - pos > 512 * 1024 {
                            pos = len - 128 * 1024;
                        }
                        if let Ok(mut file) = std::fs::File::open(&path) {
                            if file.seek(SeekFrom::Start(pos)).is_ok() {
                                let mut bytes = Vec::new();
                                if Read::take(file, len - pos).read_to_end(&mut bytes).is_ok() {
                                    // 只消费到最后一个换行（按字节定位，避免半行/多字节边界影响偏移量）
                                    if let Some(idx) = bytes.iter().rposition(|&b| b == b'\n') {
                                        let complete = &bytes[..=idx];
                                        pos += complete.len() as u64;
                                        let text = String::from_utf8_lossy(complete);
                                        for line in text.lines() {
                                            if let Some((level, message)) = pipeline.process_line(line)
                                            {
                                                let entry = logs
                                                    .lock()
                                                    .map(|mut m| m.add_log(level, &message, "sing-box"))
                                                    .ok()
                                                    .flatten();
                                                if let Some(entry) = entry {
                                                    let _ = app.emit("event:logReceived", &entry);
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                tokio::time::sleep(Duration::from_millis(300)).await;
            }
        });
    }

    /// sing-box stdout/stderr 转发：解析 → 日志管理器 → 前端事件
    /// （对应 ProxyManager.handleProcessOutput + parseAndLogLine 流水线）
    fn forward_logs(child: &mut Child, logs: SharedLogManager, app: &AppHandle) {
        use tokio::io::{AsyncBufReadExt, BufReader};
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<String>();
        if let Some(stdout) = child.stdout.take() {
            let tx = tx.clone();
            tokio::spawn(async move {
                let mut lines = BufReader::new(stdout).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    if tx.send(line).is_err() {
                        break;
                    }
                }
            });
        }
        if let Some(stderr) = child.stderr.take() {
            let tx = tx.clone();
            tokio::spawn(async move {
                let mut lines = BufReader::new(stderr).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    if tx.send(line).is_err() {
                        break;
                    }
                }
            });
        }
        drop(tx);
        let app = app.clone();
        tokio::spawn(async move {
            let mut pipeline = logs::LogPipeline::new();
            while let Some(line) = rx.recv().await {
                if let Some((level, message)) = pipeline.process_line(&line) {
                    let entry = logs
                        .lock()
                        .map(|mut m| m.add_log(level, &message, "sing-box"))
                        .ok()
                        .flatten();
                    if let Some(entry) = entry {
                        let _ = app.emit("event:logReceived", &entry);
                    }
                }
            }
        });
    }
}

async fn wait_for_exit(child: &mut Child, timeout: Duration) -> bool {
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return true,
            Ok(None) => {
                if start.elapsed() >= timeout {
                    return false;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            Err(_) => return false,
        }
    }
}
