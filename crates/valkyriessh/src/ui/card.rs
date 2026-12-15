//! Server card rendering primitives for the dashboard grid.
//!
//! A card displays a single host's name, connection status, and live
//! metrics (CPU / RAM / Disk) inside a bordered ratatui [`Block`].

use ratatui::{
    layout::{Alignment, Constraint, Direction, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, BorderType, Borders, Paragraph},
    Frame,
};

use crate::ui::theme::Theme;
use valkyriessh_core::config::app_config::ThresholdConfig;
use valkyriessh_core::event::{DetectedService, Metrics, ServiceKind};
use valkyriessh_core::ssh::client::{ConnectionStatus, MonitorMode};
use valkyriessh_core::ssh::tunnel::TunnelStatus;

// ---------------------------------------------------------------------------
// Card dimensions (kept in sync with dashboard.rs column calculation)
// ---------------------------------------------------------------------------

/// Minimum card width (characters), including borders.
/// Increased to 34 to properly display enriched format (A.4.1).
pub const CARD_MIN_WIDTH: u16 = 34;
/// Fixed card height (lines), including borders (increased for services display).
pub const CARD_HEIGHT: u16 = 9;

// ---------------------------------------------------------------------------
// Status indicators
// ---------------------------------------------------------------------------

fn status_dot(status: Option<&ConnectionStatus>, theme: &Theme) -> (&'static str, Color) {
    match status {
        Some(ConnectionStatus::Connected) => ("●", theme.text_success),
        Some(ConnectionStatus::Connecting) => ("◐", theme.text_warning),
        Some(ConnectionStatus::Failed(_)) => ("✗", theme.text_error),
        Some(ConnectionStatus::Unknown) | None => ("?", theme.text_muted),
    }
}

/// Colour of the tunnel glyph; `None` means no tunnel is running.
fn tunnel_color(status: Option<&TunnelStatus>, theme: &Theme) -> Color {
    match status {
        Some(TunnelStatus::Up) => theme.text_success,
        Some(TunnelStatus::Connecting | TunnelStatus::Retrying(_)) => theme.text_warning,
        Some(TunnelStatus::Failed(_)) => theme.text_error,
        Some(TunnelStatus::Stopped) | None => theme.text_muted,
    }
}

// ---------------------------------------------------------------------------
// Public render function
// ---------------------------------------------------------------------------

/// Host display data passed to [`render_card`].
pub struct CardData<'a> {
    pub host_name: &'a str,
    pub hostname: &'a str,
    pub user: &'a str,
    pub port: u16,
    pub tags: &'a [String],
    pub metrics: Option<&'a Metrics>,
    pub status: Option<&'a ConnectionStatus>,
    /// Detected services.
    pub services: Option<&'a [DetectedService]>,
    /// How the host is watched. A reachability host has no metrics to show.
    pub monitoring: MonitorMode,
    /// Port the reachability probe dials, when it is not the host's own.
    pub monitor_port: Option<u16>,
    /// Whether the host defines port forwards, and so has a tunnel to show.
    pub has_forwards: bool,
    /// Number of configured local port forwards (shown as a violet tunnel badge).
    pub forward_count: usize,
    /// The tunnel's status; `None` when it is not running.
    pub tunnel: Option<&'a TunnelStatus>,
}

/// The reachability line shown in place of the metric rows. Naming the probed
/// port matters: a green line for port 8443 says nothing about SSH on 22.
fn reachability_line(status: Option<&ConnectionStatus>, port: Option<u16>) -> (String, Color) {
    let (state, color) = match status {
        Some(ConnectionStatus::Connected) => ("reachable", Color::Green),
        Some(ConnectionStatus::Failed(_)) => ("unreachable", Color::Red),
        _ => ("checking", Color::DarkGray),
    };
    let text = match port {
        Some(p) => format!("─── {state} :{p} ───"),
        None => format!("─── {state} ───"),
    };
    (text, color)
}

/// Render a single server card into `rect`.
///
/// `is_selected` highlights the card border using the active theme accent
/// colour and uses thick double borders. `thresholds` carries the configured
/// metric warn/crit levels (issue #53, `[thresholds]` config section).
pub fn render_card(
    frame: &mut Frame,
    rect: Rect,
    data: &CardData<'_>,
    is_selected: bool,
    theme: &Theme,
    thresholds: &ThresholdConfig,
) {
    let host_name = data.host_name;
    let hostname = data.hostname;
    let user = data.user;
    let port = data.port;
    let tags = data.tags;
    let metrics = data.metrics;
    let status = data.status;
    // ---- Border ----
    let (dot, dot_color) = status_dot(status, theme);
    // The tunnel glyph takes two more columns from the name.
    let reserved = if data.has_forwards { 8 } else { 6 };
    let title = format!(
        " {} ",
        truncate(host_name, rect.width.saturating_sub(reserved) as usize)
    );
    let dot_span = Span::styled(format!(" {} ", dot), Style::default().fg(dot_color));
    let title_right = if data.has_forwards {
        let glyph = Style::default().fg(tunnel_color(data.tunnel, theme));
        Line::from(vec![Span::styled(" ⇄", glyph), dot_span])
    } else {
        Line::from(dot_span)
    };

    let border_color = if is_selected {
        theme.accent
    } else {
        theme.border
    };
    let title_color = if is_selected {
        theme.accent
    } else {
        theme.title
    };
    let border_type = BorderType::Rounded;

    let block = Block::default()
        .title(title)
        .title_alignment(Alignment::Left)
        .title_style(
            Style::default()
                .fg(title_color)
                .add_modifier(Modifier::BOLD),
        )
        .title_top(title_right.alignment(Alignment::Right))
        .borders(Borders::ALL)
        .border_type(border_type)
        .border_style(Style::default().fg(border_color));

    let inner = block.inner(rect);
    frame.render_widget(block, rect);

    // ---- Inner layout: 7 rows (Enriched format per A.4.1) ----
    // Row 0: hostname + user:port
    // Row 1: CPU + RAM (combined)
    // Row 2: DSK + Uptime (combined)
    // Row 3: horizontal separator
    // Row 4: services line 1
    // Row 5: services line 2
    // Row 6: tags
    if inner.height == 0 || inner.width == 0 {
        return;
    }

    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1), // hostname
            Constraint::Length(1), // cpu + ram
            Constraint::Length(1), // disk + uptime
            Constraint::Length(1), // separator
            Constraint::Length(1), // services line 1
            Constraint::Length(1), // services line 2
            Constraint::Length(1), // tags
            Constraint::Min(0),    // remainder (safety)
        ])
        .split(inner);

    // Row 0: hostname + user:port
    let user_port = format!("{}:{}", user, port);
    let hostname_trunc = truncate(
        hostname,
        inner.width.saturating_sub(user_port.len() as u16 + 1) as usize,
    );
    let addr_line = Line::from(vec![
        Span::styled(hostname_trunc, Style::default().fg(theme.text_secondary)),
        Span::raw(" "),
        Span::styled(user_port, Style::default().fg(theme.text_muted)),
    ]);
    frame.render_widget(Paragraph::new(addr_line), rows[0]);

    // Check if offline
    let is_offline = matches!(
        status,
        Some(ConnectionStatus::Failed(_)) | Some(ConnectionStatus::Unknown) | None
    ) && metrics.is_none();

    if data.monitoring != MonitorMode::Ssh {
        // Reachability host: no metrics exist, so the tiles would be a fiction.
        let (text, color) = reachability_line(status, data.monitor_port);
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(text, Style::default().fg(color)))),
            rows[1],
        );
    } else if is_offline {
        // Rows 1-2: offline message
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                "─── offline ───",
                Style::default().fg(Color::Red),
            ))),
            rows[1],
        );
    } else {
        // Row 1: CPU + RAM combined (A.4.1 spec: "CPU: ████░░ 73%  RAM: 2.1/4GB")
        let cpu = metrics.and_then(|m| m.cpu_percent);
        let ram = metrics.and_then(|m| m.ram_percent);
        frame.render_widget(
            Paragraph::new(render_cpu_ram_line(cpu, ram, theme, thresholds)),
            rows[1],
        );

        // Row 2: GPU (when available) or DSK + Uptime combined
        let gpu = metrics.and_then(|m| m.gpu_percent);
        let disk = metrics.and_then(|m| m.disk_percent);
        let uptime_str = metrics.and_then(|m| m.uptime.as_deref()).unwrap_or("");
        frame.render_widget(
            Paragraph::new(if gpu.is_some() {
                render_labeled_metric_uptime_line("GPU: ", gpu, uptime_str, theme, thresholds)
            } else {
                render_labeled_metric_uptime_line("DSK: ", disk, uptime_str, theme, thresholds)
            }),
            rows[2],
        );
    }

    // Row 3: horizontal separator
    let separator = "─".repeat(inner.width as usize);
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            separator,
            Style::default().fg(theme.border),
        ))),
        rows[3],
    );

    // Rows 4-5: services
    // Use TWO lines for services to avoid "+N" overflow
    if let Some(services) = data.services {
        if !services.is_empty() {
            let service_lines = render_services_lines(services, inner.width, 2);
            for (i, line) in service_lines.iter().enumerate() {
                if i < 2 {
                    frame.render_widget(Paragraph::new(line.clone()), rows[4 + i]);
                }
            }
        }
    }

    // Row 6: violet tunnel pill badge + tags
    let mut footer_spans: Vec<Span> = Vec::new();
    if data.forward_count > 0 {
        let label = if data.forward_count == 1 {
            " [1 Tunnel] ".to_string()
        } else {
            format!(" [{} Tunnels] ", data.forward_count)
        };
        footer_spans.push(Span::styled(
            label,
            Style::default()
                .fg(theme.form_focused_fg)
                .bg(theme.highlight)
                .add_modifier(Modifier::BOLD),
        ));
        if !tags.is_empty() {
            footer_spans.push(Span::raw(" "));
        }
    }
    if !tags.is_empty() {
        for t in tags {
            footer_spans.push(Span::styled("[", Style::default().fg(theme.border)));
            footer_spans.push(Span::styled(
                t.as_str(),
                Style::default().fg(theme.text_secondary),
            ));
            footer_spans.push(Span::styled("] ", Style::default().fg(theme.border)));
        }
    }
    if !footer_spans.is_empty() {
        frame.render_widget(Paragraph::new(Line::from(footer_spans)), rows[6]);
    }
}

// ---------------------------------------------------------------------------
// Combined metric line rendering (A.4.1 Enriched format)
// ---------------------------------------------------------------------------

/// Render CPU + RAM on one line: "CPU: ████░░ 73%  RAM: ████░░ 68%"
fn render_cpu_ram_line(
    cpu: Option<f64>,
    ram: Option<f64>,
    theme: &Theme,
    thresholds: &ThresholdConfig,
) -> Line<'static> {
    let mut spans = Vec::new();

    // CPU part with compact bar
    spans.push(Span::styled(
        "CPU: ",
        Style::default().fg(theme.text_secondary),
    ));
    if let Some(pct) = cpu {
        let bar_width = 6;
        let filled = ((pct / 100.0) * bar_width as f64).round() as usize;
        let filled = filled.min(bar_width);
        let color = crate::ui::theme::threshold_color_with(pct, thresholds);
        if filled > 0 {
            spans.push(Span::styled("█".repeat(filled), Style::default().fg(color)));
        }
        if filled < bar_width {
            spans.push(Span::styled(
                "░".repeat(bar_width - filled),
                Style::default().fg(theme.border),
            ));
        }
        spans.push(Span::styled(
            format!(" {:>3.0}%", pct),
            Style::default().fg(color).add_modifier(Modifier::BOLD),
        ));
    } else {
        spans.push(Span::styled("░░░░░░ --", Style::default().fg(theme.border)));
    }

    spans.push(Span::raw("  "));

    // RAM part with compact bar
    spans.push(Span::styled(
        "RAM: ",
        Style::default().fg(theme.text_secondary),
    ));
    if let Some(pct) = ram {
        let bar_width = 6;
        let filled = ((pct / 100.0) * bar_width as f64).round() as usize;
        let filled = filled.min(bar_width);
        let color = crate::ui::theme::threshold_color_with(pct, thresholds);
        if filled > 0 {
            spans.push(Span::styled("█".repeat(filled), Style::default().fg(color)));
        }
        if filled < bar_width {
            spans.push(Span::styled(
                "░".repeat(bar_width - filled),
                Style::default().fg(theme.border),
            ));
        }
        spans.push(Span::styled(
            format!(" {:>3.0}%", pct),
            Style::default().fg(color).add_modifier(Modifier::BOLD),
        ));
    } else {
        spans.push(Span::styled("░░░░░░ --", Style::default().fg(theme.border)));
    }

    Line::from(spans)
}

/// Render Disk or GPU + Uptime on one line: "DSK: ████░░ 61%  Up: 43 days"
fn render_labeled_metric_uptime_line(
    label: &'static str,
    metric: Option<f64>,
    uptime: &str,
    theme: &Theme,
    thresholds: &ThresholdConfig,
) -> Line<'static> {
    let mut spans = Vec::new();

    spans.push(Span::styled(
        label,
        Style::default().fg(theme.text_secondary),
    ));
    if let Some(pct) = metric {
        let bar_width = 6;
        let filled = ((pct / 100.0) * bar_width as f64).round() as usize;
        let filled = filled.min(bar_width);
        let color = crate::ui::theme::threshold_color_with(pct, thresholds);
        if filled > 0 {
            spans.push(Span::styled("█".repeat(filled), Style::default().fg(color)));
        }
        if filled < bar_width {
            spans.push(Span::styled(
                "░".repeat(bar_width - filled),
                Style::default().fg(theme.border),
            ));
        }
        spans.push(Span::styled(
            format!(" {:>3.0}%", pct),
            Style::default().fg(color).add_modifier(Modifier::BOLD),
        ));
    } else {
        spans.push(Span::styled("░░░░░░ --", Style::default().fg(theme.border)));
    }

    spans.push(Span::raw("  "));

    // Uptime part - no truncation, always show full uptime
    if !uptime.is_empty() {
        let uptime_display = format!("Up: {}", uptime);
        spans.push(Span::styled(
            uptime_display,
            Style::default().fg(Color::DarkGray),
        ));
    }

    Line::from(spans)
}

// ---------------------------------------------------------------------------
// Service rendering
// ---------------------------------------------------------------------------

/// Render services, ONE service per line (user requirement).
/// Returns up to `max_lines` lines with services displayed.
/// Example line: "🐳 Docker: 4 running"
fn render_services_lines(
    services: &[DetectedService],
    width: u16,
    max_lines: usize,
) -> Vec<Line<'static>> {
    let mut lines = Vec::new();

    for service in services.iter().take(max_lines) {
        let (icon, _) = service_icon(&service.kind);
        let color = Color::DarkGray;

        // Format: "🐳 Docker: 4 running"
        let service_name = service_name_short(&service.kind);
        let info = service_info(service);

        // Build line with icon, name, and info (truncate if too long)
        let text = if !info.is_empty() {
            format!("{} {}: {}", icon, service_name, info)
        } else {
            // If no info (e.g., systemd with no metrics), skip this service
            continue;
        };

        // Truncate to fit width
        let truncated = truncate(&text, (width as usize).saturating_sub(1));

        lines.push(Line::from(Span::styled(
            truncated,
            Style::default().fg(color),
        )));
    }

    lines
}

/// Get icon and color for a service kind.
fn service_icon(kind: &ServiceKind) -> (&'static str, Color) {
    match kind {
        ServiceKind::Docker => ("🐳", Color::Cyan),
        ServiceKind::Nginx => ("🌐", Color::Green),
        ServiceKind::PostgreSQL => ("🐘", Color::Blue),
        ServiceKind::Redis => ("📦", Color::Red),
        ServiceKind::NodeJS => ("🟢", Color::Green),
    }
}

/// Get short service name for display (A.4.1 format).
fn service_name_short(kind: &ServiceKind) -> &str {
    match kind {
        ServiceKind::Docker => "Docker",
        ServiceKind::Nginx => "Nginx",
        ServiceKind::PostgreSQL => "PG",
        ServiceKind::Redis => "Redis",
        ServiceKind::NodeJS => "Node",
    }
}

/// Extract detailed info for a service per A.4.1 spec.
/// Examples: "8 containers", "repl lag 2.3s", "0 errors/5min"
fn service_info(service: &DetectedService) -> String {
    use valkyriessh_core::event::MetricValue;

    match service.kind {
        ServiceKind::Docker => {
            // Show detailed container breakdown: "4 running, 2 stopped, 1 restarting"
            if service.metrics.is_empty() {
                return String::new(); // no metrics yet
            }

            let mut running = 0i64;
            let mut stopped = 0i64;
            let mut restarting = 0i64;

            for metric in &service.metrics {
                let MetricValue::Integer(n) = metric.value;
                match metric.name.as_str() {
                    "containers_running" => running = n,
                    "containers_stopped" => stopped = n,
                    "containers_restarting" => restarting = n,
                    _ => {}
                }
            }

            let total = running + stopped + restarting;
            if total == 0 {
                return String::from("no containers");
            }

            // Build status string with only non-zero counts
            let mut parts = Vec::new();
            if running > 0 {
                parts.push(format!("{} running", running));
            }
            if stopped > 0 {
                parts.push(format!("{} stopped", stopped));
            }
            if restarting > 0 {
                parts.push(format!("{} restarting", restarting));
            }

            parts.join(", ")
        }
        ServiceKind::PostgreSQL => {
            // Show replication lag if present (A.4.1: "repl lag 2.3s")
            for metric in &service.metrics {
                if metric.name == "replication_lag_seconds" {
                    let MetricValue::Integer(lag) = metric.value;
                    if lag > 0 {
                        return format!("repl lag {}s", lag);
                    }
                }
            }
            String::from("ok")
        }
        ServiceKind::Nginx => {
            // Show error count (A.4.1 format)
            for metric in &service.metrics {
                if metric.name == "recent_502_504_errors" {
                    let MetricValue::Integer(errors) = metric.value;
                    if errors > 0 {
                        return format!("{} errors/5min", errors);
                    }
                }
            }
            String::from("ok")
        }
        ServiceKind::Redis => {
            // Show memory usage
            let mut mem_used = 0i64;
            for metric in &service.metrics {
                if metric.name == "memory_used_mb" {
                    let MetricValue::Integer(mb) = metric.value;
                    mem_used = mb;
                }
            }
            if mem_used > 0 {
                format!("{}MB used", mem_used)
            } else {
                String::from("ok")
            }
        }
        ServiceKind::NodeJS => {
            // Show node processes count
            let mut node_processes = 0i64;
            for metric in &service.metrics {
                if metric.name == "node_processes" {
                    let MetricValue::Integer(count) = metric.value;
                    node_processes = count;
                }
            }
            if node_processes > 0 {
                format!("{} process(es)", node_processes)
            } else {
                String::from("no processes")
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Utility
// ---------------------------------------------------------------------------

fn truncate(s: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    // Walk char boundaries without collecting into a Vec<char>.
    let mut iter = s.char_indices();
    match iter.nth(max_chars.saturating_sub(1)) {
        // Fewer than max_chars characters — return as-is.
        None => s.to_string(),
        Some((byte_pos, _)) => {
            if iter.next().is_none() {
                // Exactly max_chars characters — return as-is.
                s.to_string()
            } else {
                // More than max_chars characters — truncate and append ellipsis.
                format!("{}…", &s[..byte_pos])
            }
        }
    }
}
