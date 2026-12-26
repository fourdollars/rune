use pulldown_cmark::{Event, Parser, Tag, TagEnd};
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{
    Block, Borders, Clear, List, ListItem, ListState, Paragraph, Scrollbar, ScrollbarOrientation,
    ScrollbarState, Wrap,
};
use ratatui::Frame;

use crate::tui::app::{
    App, ChatEntry, ConnectionState, CreateField, Modal, WorkspaceModalState, WsModalMode,
};
use crate::tui::keymap::{HelpAccent, HELP_SECTIONS, STATUS_HINTS};
use crate::workspace::WorkspaceBackendKind;

const INPUT_PROMPT: &str = "> ";
const SHELL_INPUT_PROMPT: &str = "! ";
const MAX_INPUT_ROWS: u16 = 4;
const USER_MSG_BG: Color = Color::Rgb(42, 46, 56);

pub fn draw(frame: &mut Frame, app: &App) -> u16 {
    let area = frame.area();
    let (input_lines, cursor_row, cursor_col) =
        layout_input(&app.input, app.cursor, area.width as usize);
    let input_height = (input_lines.len() as u16)
        .clamp(1, MAX_INPUT_ROWS)
        .min(area.height.saturating_sub(2).max(1));
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Min(5),
            Constraint::Length(input_height),
            Constraint::Length(1),
        ])
        .split(area);

    draw_header(frame, app, chunks[0]);
    let max_scroll = draw_chat(frame, app, chunks[1]);
    draw_input(frame, app, chunks[2], input_lines, cursor_row, cursor_col);
    draw_status_bar(frame, app, chunks[3]);

    if let Some(ref ac) = app.autocomplete {
        draw_autocomplete(frame, ac, chunks[2]);
    }

    match &app.modal {
        Modal::None => {}
        Modal::WorkspaceManager(wm) => draw_workspace_modal(frame, wm, area),
        Modal::Reconnect => draw_reconnect_modal(frame, app, area),
        Modal::Approval(pending) => draw_approval_modal(frame, pending, area),
        Modal::Files(fm) => draw_files_modal(frame, fm, area),
        Modal::ModelPicker(mp) => draw_model_picker_modal(frame, app, mp, area),
        Modal::ThinkingPicker(tp) => draw_thinking_picker_modal(frame, app, tp, area),
        Modal::AgentQueue { selected } => draw_agent_queue_modal(frame, app, *selected, area),
        Modal::Help(scroll) => draw_help_modal(frame, *scroll, area),
    }
    max_scroll
}

fn hsv_to_rgb(h_deg: f32, s: f32, v: f32) -> (u8, u8, u8) {
    let h = h_deg.rem_euclid(360.0) / 60.0;
    let c = v * s;
    let x = c * (1.0 - (h.rem_euclid(2.0) - 1.0).abs());
    let (r1, g1, b1) = match h as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let m = v - c;
    (
        ((r1 + m) * 255.0).round() as u8,
        ((g1 + m) * 255.0).round() as u8,
        ((b1 + m) * 255.0).round() as u8,
    )
}

fn rainbow_spans(text: &str, phase_secs: f32) -> Vec<Span<'static>> {
    let hue_offset = phase_secs * 90.0;
    text.chars()
        .enumerate()
        .map(|(i, ch)| {
            let (r, g, b) = hsv_to_rgb(hue_offset + (i as f32) * 28.0, 0.85, 1.0);
            Span::styled(
                ch.to_string(),
                Style::default()
                    .fg(Color::Rgb(r, g, b))
                    .add_modifier(Modifier::BOLD),
            )
        })
        .collect()
}

fn copilot_braille_meter(pct: Option<f64>) -> String {
    const LEFT_COL: [u32; 5] = [0x00, 0x40, 0x44, 0x46, 0x47];
    const RIGHT_COL: [u32; 5] = [0x00, 0x80, 0xA0, 0xB0, 0xB8];
    let total_dots = match pct {
        Some(p) => ((p.clamp(0.0, 100.0) / 100.0) * 16.0).round() as usize,
        None => 16,
    };
    let mut out = String::with_capacity(6);
    for cell_idx in 0..2 {
        let cell_dots = total_dots.saturating_sub(cell_idx * 8).min(8);
        let left = cell_dots.min(4);
        let right = cell_dots.saturating_sub(4);
        if let Some(ch) = char::from_u32(0x2800 + (LEFT_COL[left] | RIGHT_COL[right])) {
            out.push(ch);
        }
    }
    out
}

fn format_copilot_quota_badge(
    usage: &crate::provider::ProviderUsageStats,
) -> Option<(String, Style)> {
    if usage.provider != "github-copilot" {
        return None;
    }

    let pct = usage.quota_percent_remaining.or_else(|| {
        match (usage.quota_remaining, usage.quota_entitlement) {
            (Some(rem), Some(ent)) if ent > 0 => Some((rem as f64 / ent as f64) * 100.0),
            _ => None,
        }
    });

    let unlimited = usage
        .details
        .as_ref()
        .and_then(|d| d.get("quota_snapshots"))
        .and_then(|qs| {
            qs.get("premium_interactions")
                .or_else(|| qs.as_object().and_then(|m| m.values().next()))
        })
        .and_then(|snap| snap.get("unlimited"))
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    if unlimited {
        return None;
    }

    let meter = copilot_braille_meter(pct);
    let style = match pct {
        Some(p) if p >= 75.0 => Style::default().fg(Color::Green),
        Some(p) if p >= 25.0 => Style::default().fg(Color::Yellow),
        Some(_) => Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
        None => Style::default().fg(Color::Green),
    };

    let text = match (usage.quota_remaining, usage.quota_entitlement, pct) {
        (Some(rem), Some(ent), Some(p)) if ent > 0 => {
            format!("[{}] {}/{} ({:.0}%)", meter, rem, ent, p)
        }
        (Some(rem), Some(ent), None) if ent > 0 => format!("[{}] {}/{}", meter, rem, ent),
        (Some(rem), _, Some(p)) if rem > 0 => format!("[{}] {} ({:.0}%)", meter, rem, p),
        (Some(rem), _, None) if rem > 0 => format!("[{}] {}", meter, rem),
        (_, _, Some(p)) => format!("[{}] {:.0}%", meter, p),
        _ => return None,
    };

    Some((text, style))
}

fn format_policy_badge(mode: &str) -> (String, Style) {
    let style = match mode {
        "unrestricted" => Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
        "confirm" => Style::default().fg(Color::Yellow),
        "allowlist" => Style::default().fg(Color::Green),
        _ => Style::default().fg(Color::Yellow),
    };
    (format!(" [{}] ", mode), style)
}

fn draw_header(frame: &mut Frame, app: &App, area: Rect) {
    let ws_name = app
        .workspace
        .as_ref()
        .map(|w| w.config.name.as_str())
        .unwrap_or("(none)");
    let (conn_color, conn_text) = match &app.connection {
        ConnectionState::Connected => (Color::Green, app.store_label.as_str()),
        ConnectionState::Local => (Color::Cyan, app.store_label.as_str()),
        ConnectionState::Disconnected(_) => (Color::Red, "Disconnected"),
        ConnectionState::AuthRequired(_) => (Color::Yellow, "Auth Required"),
        ConnectionState::Unconfigured => (Color::DarkGray, "unconfigured"),
    };
    let mut spans = rainbow_spans(" ᚱᚢᚾᛖ", app.started_at.elapsed().as_secs_f32());
    spans.extend([
        Span::raw(" │ "),
        Span::styled(
            ws_name,
            Style::default()
                .fg(Color::Yellow)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw(" │ "),
        Span::styled(
            app.active_work_dir_display(),
            Style::default().fg(Color::White),
        ),
        Span::raw(" │ "),
        Span::styled(conn_text, Style::default().fg(conn_color)),
        Span::raw(" │ Model: "),
        Span::styled(
            if app.active_model.is_empty() {
                "default"
            } else {
                &app.active_model
            },
            Style::default().fg(Color::Magenta),
        ),
        Span::styled(
            format!(" [{}]", app.thinking_level),
            Style::default().fg(Color::Cyan),
        ),
    ]);
    let left_line = Line::from(spans);

    let (policy_text, policy_style) = format_policy_badge(&app.policy_mode);
    let badge_w = Span::raw(&policy_text).width() as u16;
    if area.width > badge_w + 6 {
        let cols = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Min(0), Constraint::Length(badge_w)])
            .split(area);
        frame.render_widget(Paragraph::new(left_line), cols[0]);
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(policy_text, policy_style))),
            cols[1],
        );
        return;
    }

    frame.render_widget(Paragraph::new(left_line), area);
}

fn flatten_single_line(s: &str) -> String {
    s.replace(['\r', '\n'], " ").trim().to_string()
}

fn draw_chat(frame: &mut Frame, app: &App, area: Rect) -> u16 {
    let mut lines: Vec<Line<'static>> = Vec::new();
    for entry in &app.entries {
        match entry {
            ChatEntry::User(text) => {
                let row_style = Style::default().bg(USER_MSG_BG);
                let text_style = Style::default().fg(Color::White).bg(USER_MSG_BG);
                let prompt_style = Style::default()
                    .fg(Color::Green)
                    .bg(USER_MSG_BG)
                    .add_modifier(Modifier::BOLD);
                for (idx, part) in text.split('\n').enumerate() {
                    if idx == 0 {
                        lines.push(
                            Line::from(vec![
                                Span::styled("❯ ", prompt_style),
                                Span::styled(part.to_string(), text_style),
                            ])
                            .style(row_style),
                        );
                    } else {
                        lines.push(
                            Line::from(vec![Span::styled(format!("  {}", part), text_style)])
                                .style(row_style),
                        );
                    }
                }
                lines.push(Line::from(""));
            }
            ChatEntry::Assistant { content, meta } => {
                let rendered = render_markdown(content);
                lines.extend(rendered.lines);
                if let Some(m) = meta {
                    lines.push(Line::from(Span::styled(
                        format!("  {}", m.summary_line()),
                        Style::default().fg(Color::DarkGray),
                    )));
                }
                lines.push(Line::from(""));
            }
            ChatEntry::Tool {
                name,
                args_preview,
                done,
                is_error,
                output_preview,
            } => {
                let is_md = name.ends_with("_markdown");
                let badge_color = if *is_error {
                    Color::Red
                } else if is_md {
                    Color::Magenta
                } else {
                    Color::Yellow
                };
                let status = if !*done {
                    "..."
                } else if *is_error {
                    "ERR"
                } else {
                    "OK"
                };
                lines.push(Line::from(vec![
                    Span::styled("┌─ ", Style::default().fg(badge_color)),
                    Span::styled(
                        format!("Tool: {} ", name),
                        Style::default()
                            .fg(badge_color)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(format!("[{}] ", status), Style::default().fg(badge_color)),
                    Span::styled(
                        flatten_single_line(args_preview),
                        Style::default().fg(Color::DarkGray),
                    ),
                ]));
                if *done && !output_preview.is_empty() {
                    lines.push(Line::from(vec![
                        Span::styled("└─ ", Style::default().fg(badge_color)),
                        Span::styled(
                            flatten_single_line(output_preview),
                            Style::default().fg(if *is_error { Color::Red } else { Color::Gray }),
                        ),
                    ]));
                }
            }
            ChatEntry::Shell {
                command,
                output,
                done,
                exit_code,
                duration_ms,
                record,
                ..
            } => {
                let badge_color = if !*done {
                    Color::Cyan
                } else if *exit_code == Some(0) {
                    Color::Green
                } else {
                    Color::Red
                };
                let status = if !*done {
                    "...".to_string()
                } else if *exit_code == Some(0) {
                    "OK".to_string()
                } else if let Some(code) = exit_code {
                    format!("ERR {}", code)
                } else {
                    "ERR".to_string()
                };
                let mut header_spans = vec![
                    Span::styled("┌─ ", Style::default().fg(badge_color)),
                    Span::styled(
                        "Shell: ! ",
                        Style::default()
                            .fg(badge_color)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(format!("[{}] ", status), Style::default().fg(badge_color)),
                ];
                if !*record {
                    header_spans.push(Span::styled(
                        "[no-history] ",
                        Style::default()
                            .fg(Color::DarkGray)
                            .add_modifier(Modifier::ITALIC),
                    ));
                }
                header_spans.push(Span::styled(
                    command.clone(),
                    Style::default().fg(Color::White),
                ));
                if *done && *duration_ms > 0 {
                    header_spans.push(Span::styled(
                        format!(" ({})", crate::tui::history::format_duration(*duration_ms)),
                        Style::default().fg(Color::DarkGray),
                    ));
                }
                lines.push(Line::from(header_spans));
                if !output.is_empty() {
                    const MAX_SHELL_LINES: usize = 200;
                    let all_lines: Vec<&str> = output.trim_end_matches('\n').split('\n').collect();
                    let shown = all_lines.len().min(MAX_SHELL_LINES);
                    let body_color = if !*done || *exit_code == Some(0) {
                        Color::Gray
                    } else {
                        Color::Red
                    };
                    for out_line in &all_lines[..shown] {
                        lines.push(Line::from(vec![
                            Span::styled("│ ", Style::default().fg(badge_color)),
                            Span::styled((*out_line).to_string(), Style::default().fg(body_color)),
                        ]));
                    }
                    if all_lines.len() > MAX_SHELL_LINES {
                        lines.push(Line::from(vec![
                            Span::styled("│ ", Style::default().fg(badge_color)),
                            Span::styled(
                                format!(
                                    "... ({} more lines truncated)",
                                    all_lines.len() - MAX_SHELL_LINES
                                ),
                                Style::default()
                                    .fg(Color::DarkGray)
                                    .add_modifier(Modifier::ITALIC),
                            ),
                        ]));
                    }
                    if *done {
                        lines.push(Line::from(Span::styled(
                            "└─",
                            Style::default().fg(badge_color),
                        )));
                    }
                }
            }
            ChatEntry::System(text) => {
                for (idx, part) in text.split('\n').enumerate() {
                    let prefix = if idx == 0 { "• " } else { "  " };
                    lines.push(Line::from(Span::styled(
                        format!("{}{}", prefix, part),
                        Style::default()
                            .fg(Color::DarkGray)
                            .add_modifier(Modifier::ITALIC),
                    )));
                }
            }
        }
    }

    if app.running {
        lines.push(Line::from(Span::styled(
            "⏳ Thinking...",
            Style::default().fg(Color::Cyan),
        )));
    }

    let inner_height = area.height.saturating_sub(1) as usize;
    let visual_lines = wrap_styled_lines(lines, area.width as usize);
    let max_scroll = visual_lines.len().saturating_sub(inner_height) as u16;
    let clamped_offset = app.scroll_from_bottom.min(max_scroll);
    let scroll_y = max_scroll.saturating_sub(clamped_offset);

    // Render pre-wrapped lines without Paragraph::wrap so `max_scroll` is 100% exact.
    let chat = Paragraph::new(Text::from(visual_lines))
        .block(
            Block::default()
                .borders(Borders::TOP)
                .border_style(Style::default().fg(Color::DarkGray)),
        )
        .scroll((scroll_y, 0));
    frame.render_widget(chat, area);
    max_scroll
}

/// Pre-wrap styled `Line`s to exact visual rows (each row `<= max_width` columns, CJK-aware)
/// so `Paragraph::scroll` matches the rendered height with zero drift.
fn wrap_styled_lines(lines: Vec<Line<'static>>, max_width: usize) -> Vec<Line<'static>> {
    if max_width == 0 {
        return lines;
    }
    let mut out: Vec<Line<'static>> = Vec::new();
    for line in lines {
        let line_style = line.style;
        let fill_bg = line_style.bg.is_some();
        if line.spans.is_empty() {
            if fill_bg {
                out.push(
                    Line::from(Span::styled(" ".repeat(max_width), line_style)).style(line_style),
                );
            } else {
                out.push(Line::from(""));
            }
            continue;
        }
        let mut cur_spans: Vec<Span<'static>> = Vec::new();
        let mut col = 0usize;

        for span in line.spans {
            let style = span.style;
            for part in span.content.split('\n') {
                let mut buf = String::new();
                for ch in part.chars() {
                    let mut tmp = [0u8; 4];
                    let cw = Span::raw(&*ch.encode_utf8(&mut tmp)).width();
                    if col > 0 && col + cw > max_width {
                        if !buf.is_empty() {
                            cur_spans.push(Span::styled(std::mem::take(&mut buf), style));
                        }
                        if fill_bg && col < max_width {
                            cur_spans.push(Span::styled(" ".repeat(max_width - col), line_style));
                        }
                        out.push(Line::from(std::mem::take(&mut cur_spans)).style(line_style));
                        col = 0;
                    }
                    buf.push(ch);
                    col += cw;
                }
                if !buf.is_empty() {
                    cur_spans.push(Span::styled(buf, style));
                }
            }
        }
        if fill_bg && col < max_width {
            cur_spans.push(Span::styled(" ".repeat(max_width - col), line_style));
        }
        out.push(Line::from(cur_spans).style(line_style));
    }
    out
}

/// Wrap the input buffer into exact visual rows (prefixed with `> `, or `! ` in shell mode)
/// and return `(lines, cursor_row, cursor_col)` so height and cursor placement never drift.
fn layout_input(
    input: &str,
    cursor_byte: usize,
    width: usize,
) -> (Vec<Line<'static>>, usize, usize) {
    let max_width = width.max(1);
    let (prompt, display_input, cursor, prompt_color) = if let Some(rest) = input.strip_prefix('!')
    {
        (
            SHELL_INPUT_PROMPT,
            rest,
            cursor_byte.saturating_sub(1).min(rest.len()),
            Color::Yellow,
        )
    } else {
        (
            INPUT_PROMPT,
            input,
            cursor_byte.min(input.len()),
            Color::Cyan,
        )
    };
    let prompt_style = Style::default()
        .fg(prompt_color)
        .add_modifier(Modifier::BOLD);
    let prompt_w = Span::raw(prompt).width();

    let mut lines: Vec<Line<'static>> = Vec::new();
    let mut cur_spans: Vec<Span<'static>> = vec![Span::styled(prompt, prompt_style)];
    let mut buf = String::new();
    let mut col = prompt_w.min(max_width);
    let mut cursor_row = 0usize;
    let mut cursor_col = col;
    let mut cursor_set = false;

    for (byte_idx, ch) in display_input.char_indices() {
        if !cursor_set && byte_idx >= cursor {
            cursor_row = lines.len();
            cursor_col = col;
            cursor_set = true;
        }
        if ch == '\n' {
            if !buf.is_empty() {
                cur_spans.push(Span::raw(std::mem::take(&mut buf)));
            }
            lines.push(Line::from(std::mem::take(&mut cur_spans)));
            let indent = " ".repeat(prompt_w);
            col = prompt_w.min(max_width);
            cur_spans.push(Span::raw(indent));
            continue;
        }
        let mut tmp = [0u8; 4];
        let cw = Span::raw(&*ch.encode_utf8(&mut tmp)).width();
        if col > 0 && col + cw > max_width {
            if !buf.is_empty() {
                cur_spans.push(Span::raw(std::mem::take(&mut buf)));
            }
            lines.push(Line::from(std::mem::take(&mut cur_spans)));
            col = 0;
        }
        buf.push(ch);
        col += cw;
    }

    if !cursor_set {
        cursor_row = lines.len();
        cursor_col = col;
    }
    if !buf.is_empty() {
        cur_spans.push(Span::raw(buf));
    }
    lines.push(Line::from(cur_spans));

    (lines, cursor_row, cursor_col)
}

fn draw_input(
    frame: &mut Frame,
    app: &App,
    area: Rect,
    lines: Vec<Line<'static>>,
    cursor_row: usize,
    cursor_col: usize,
) {
    let visible_rows = area.height as usize;
    let scroll_y = cursor_row.saturating_sub(visible_rows.saturating_sub(1)) as u16;
    let input = Paragraph::new(Text::from(lines)).scroll((scroll_y, 0));
    frame.render_widget(input, area);

    // Only place cursor in the main input box when no modal is open.
    if matches!(app.modal, Modal::None) && area.width > 0 && area.height > 0 {
        let max_row = area.height.saturating_sub(1);
        let max_col = area.width.saturating_sub(1) as usize;
        let x = area.x + cursor_col.min(max_col) as u16;
        let y = area.y + (cursor_row.saturating_sub(scroll_y as usize) as u16).min(max_row);
        frame.set_cursor_position((x, y));
    }
}

fn draw_status_bar(frame: &mut Frame, app: &App, area: Rect) {
    let usage_badge = (!app.usage.is_empty()).then(|| app.usage.status_badge());
    let quota_badge = app
        .provider_usage
        .as_ref()
        .and_then(format_copilot_quota_badge);

    let build_right = |show_usage: bool, show_quota: bool| -> (Vec<Span<'static>>, u16) {
        let mut r: Vec<Span<'static>> = Vec::new();
        if show_usage {
            if let Some(ref u) = usage_badge {
                r.push(Span::raw(" "));
                r.push(Span::styled(u.clone(), Style::default().fg(Color::Cyan)));
            }
        }
        if show_quota {
            if let Some((ref text, style)) = quota_badge {
                if !r.is_empty() {
                    r.push(Span::styled(" │ ", Style::default().fg(Color::DarkGray)));
                } else {
                    r.push(Span::raw(" "));
                }
                r.push(Span::styled(text.clone(), style));
            }
        }
        if !r.is_empty() {
            r.push(Span::raw(" "));
        }
        let w = r.iter().map(|s| s.width()).sum::<usize>() as u16;
        (r, w)
    };

    let min_left: u16 = if app.running { 12 } else { 4 };
    let (right_spans, right_w) = {
        let full = build_right(usage_badge.is_some(), quota_badge.is_some());
        if full.1 > 0 && area.width >= full.1.saturating_add(min_left) {
            full
        } else if quota_badge.is_some() {
            let q_only = build_right(false, true);
            if area.width > q_only.1.saturating_add(2) {
                q_only
            } else {
                (Vec::new(), 0)
            }
        } else if usage_badge.is_some() {
            let u_only = build_right(true, false);
            if area.width >= u_only.1.saturating_add(min_left) {
                u_only
            } else {
                (Vec::new(), 0)
            }
        } else {
            (Vec::new(), 0)
        }
    };

    let left_avail = area.width.saturating_sub(right_w) as usize;
    let mut left_spans: Vec<Span<'static>> = vec![Span::raw(" ")];
    let mut used = 1usize;
    if app.running {
        let run_text = "running...";
        left_spans.push(Span::styled(
            run_text,
            Style::default()
                .fg(Color::Green)
                .add_modifier(Modifier::BOLD),
        ));
        used += Span::raw(run_text).width();
    }

    if let Some(ref wname) = app.remote_agent_state.active_name {
        let (w_color, w_state) = match app.remote_agent_state.status {
            crate::tui::app::RemoteAgentConnStatus::Online => (Color::Green, "idle"),
            crate::tui::app::RemoteAgentConnStatus::Running => (Color::Yellow, "busy"),
            crate::tui::app::RemoteAgentConnStatus::Connecting => (Color::Cyan, "..."),
            crate::tui::app::RemoteAgentConnStatus::Error(_) => (Color::Red, "err"),
            crate::tui::app::RemoteAgentConnStatus::Offline => (Color::DarkGray, "off"),
        };
        let sep_w = if used > 1 { " │ " } else { "" };
        let label = format!("W:{} ({})", wname, w_state);
        if used + Span::raw(sep_w).width() + Span::raw(&label).width() <= left_avail {
            if !sep_w.is_empty() {
                left_spans.push(Span::styled(sep_w, Style::default().fg(Color::DarkGray)));
                used += Span::raw(sep_w).width();
            }
            left_spans.push(Span::styled(label.clone(), Style::default().fg(w_color)));
            used += Span::raw(label).width();
        }
    }

    // Q10: bottom status bar shows Queue count ONLY when queue_len > 0.
    let q_len = app.remote_agent_state.queued_tasks.len();
    if q_len > 0 {
        let sep_q = if used > 1 { " │ " } else { "" };
        let q_label = format!("[Ctrl+Q] Queue ({})", q_len);
        if used + Span::raw(sep_q).width() + Span::raw(&q_label).width() <= left_avail {
            if !sep_q.is_empty() {
                left_spans.push(Span::styled(sep_q, Style::default().fg(Color::DarkGray)));
                used += Span::raw(sep_q).width();
            }
            left_spans.push(Span::styled(
                q_label.clone(),
                Style::default()
                    .fg(Color::Yellow)
                    .add_modifier(Modifier::BOLD),
            ));
            used += Span::raw(q_label).width();
        }
    }

    let compact_hint = "[?] Help";
    let sep = if used > 1 { " │ " } else { "" };
    let sep_w = Span::raw(sep).width();
    let full_w = Span::raw(STATUS_HINTS).width();
    let compact_w = Span::raw(compact_hint).width();
    if used + sep_w + full_w <= left_avail {
        if !sep.is_empty() {
            left_spans.push(Span::styled(sep, Style::default().fg(Color::DarkGray)));
        }
        left_spans.push(Span::styled(
            STATUS_HINTS,
            Style::default().fg(Color::DarkGray),
        ));
    } else if used + sep_w + compact_w <= left_avail {
        if !sep.is_empty() {
            left_spans.push(Span::styled(sep, Style::default().fg(Color::DarkGray)));
        }
        left_spans.push(Span::styled(
            compact_hint,
            Style::default().fg(Color::DarkGray),
        ));
    }

    if right_w > 0 {
        let cols = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Min(0), Constraint::Length(right_w)])
            .split(area);
        frame.render_widget(Paragraph::new(Line::from(left_spans)), cols[0]);
        frame.render_widget(Paragraph::new(Line::from(right_spans)), cols[1]);
    } else {
        frame.render_widget(Paragraph::new(Line::from(left_spans)), area);
    }
}

fn draw_autocomplete(frame: &mut Frame, ac: &crate::tui::app::AutocompleteState, input_area: Rect) {
    let visible_rows = ac.items.len().min(8);
    let height = (visible_rows as u16) + 2;
    let y = input_area.y.saturating_sub(height);
    let width = input_area.width.min(80);
    let popup = Rect::new(input_area.x, y, width, height);
    frame.render_widget(Clear, popup);

    let offset = if visible_rows == 0 {
        0
    } else {
        ac.selected
            .saturating_sub(visible_rows.saturating_sub(1))
            .min(ac.items.len().saturating_sub(visible_rows))
    };

    let items: Vec<ListItem> = ac.items[offset..offset + visible_rows]
        .iter()
        .enumerate()
        .map(|(i, (_, label))| {
            let abs_idx = offset + i;
            let is_highlighted = abs_idx == ac.selected && ac.selection_touched;
            let style = if is_highlighted {
                Style::default()
                    .bg(Color::Blue)
                    .fg(Color::White)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default()
            };
            ListItem::new(label.as_str()).style(style)
        })
        .collect();
    let title = if ac.trigger == '!' {
        let pos = if ac.selection_touched {
            ac.selected + 1
        } else {
            0
        };
        if ac.items.len() < ac.total_count {
            format!(
                " Complete (! {}/{} · {} total) ",
                pos,
                ac.items.len(),
                ac.total_count
            )
        } else {
            format!(" Complete (! {}/{}) ", pos, ac.items.len())
        }
    } else {
        format!(" Complete ({}) ", ac.trigger)
    };
    let list = List::new(items).block(Block::default().borders(Borders::ALL).title(title));
    frame.render_widget(list, popup);
}

fn centered_rect(percent_x: u16, height: u16, area: Rect) -> Rect {
    let width = (area.width * percent_x / 100).max(40).min(area.width);
    let h = height.min(area.height);
    let x = area.x + (area.width.saturating_sub(width)) / 2;
    let y = area.y + (area.height.saturating_sub(h)) / 2;
    Rect::new(x, y, width, h)
}

/// Slice a single-line text field horizontally so the cursor stays within `max_width` columns.
/// Returns `(visible_slice, cursor_column_within_slice)`.
fn visible_text_window(value: &str, cursor_byte: usize, max_width: usize) -> (String, usize) {
    if max_width == 0 {
        return (String::new(), 0);
    }
    let cursor = cursor_byte.min(value.len());
    let chars: Vec<(usize, char, usize)> = value
        .char_indices()
        .map(|(i, c)| {
            let mut buf = [0u8; 4];
            let s: &str = c.encode_utf8(&mut buf);
            (i, c, Span::raw(s).width())
        })
        .collect();

    // Find char index corresponding to `cursor` byte offset
    let cursor_idx = chars
        .iter()
        .position(|(i, _, _)| *i >= cursor)
        .unwrap_or(chars.len());

    // Prefix width up to cursor
    let total_before: usize = chars[..cursor_idx].iter().map(|(_, _, w)| *w).sum();
    let keep_budget = max_width.saturating_sub(1); // leave 1 col for cursor at end of line

    // Walk backward from cursor to pick start char when text overflows
    let mut start_idx = 0usize;
    if total_before > keep_budget {
        let mut width_acc = 0usize;
        start_idx = cursor_idx;
        while start_idx > 0 {
            let cw = chars[start_idx - 1].2;
            if width_acc + cw > keep_budget {
                break;
            }
            width_acc += cw;
            start_idx -= 1;
        }
    }

    // Walk forward from start_idx within max_width
    let mut end_idx = start_idx;
    let mut used = 0usize;
    while end_idx < chars.len() {
        let cw = chars[end_idx].2;
        if used + cw > max_width && end_idx >= cursor_idx {
            break;
        }
        used += cw;
        end_idx += 1;
    }

    let visible: String = chars[start_idx..end_idx]
        .iter()
        .map(|(_, c, _)| *c)
        .collect();
    let cursor_col: usize = chars[start_idx..cursor_idx]
        .iter()
        .map(|(_, _, w)| *w)
        .sum();
    (visible, cursor_col.min(max_width.saturating_sub(1)))
}

fn draw_agent_queue_modal(frame: &mut Frame, app: &App, selected: usize, area: Rect) {
    let popup = centered_rect(76, 18, area);
    frame.render_widget(Clear, popup);

    let mut items: Vec<ListItem> = Vec::new();
    let mut idx = 0usize;
    if let Some(ref active) = app.remote_agent_state.active_task {
        let elapsed = active.started_at.elapsed().as_secs();
        let preview: String = active.prompt.chars().take(48).collect();
        let line = format!(
            "[RUNNING {}s] {} ({}, {}) — {}",
            elapsed, active.caller, active.origin, active.session_id, preview
        );
        let style = if idx == selected {
            Style::default()
                .fg(Color::Black)
                .bg(Color::Yellow)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(Color::Yellow)
        };
        items.push(ListItem::new(line).style(style));
        idx += 1;
    }

    for q in &app.remote_agent_state.queued_tasks {
        let line = format!(
            "[#{}] {} ({}, {}) — {}",
            q.position, q.caller, q.origin, q.session_id, q.prompt_preview
        );
        let style = if idx == selected {
            Style::default()
                .fg(Color::Black)
                .bg(Color::Cyan)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default()
        };
        items.push(ListItem::new(line).style(style));
        idx += 1;
    }

    if items.is_empty() {
        items.push(
            ListItem::new("  No active or queued remote agent tasks.")
                .style(Style::default().fg(Color::DarkGray)),
        );
    }

    let title = format!(
        " Remote Agent Queue ({} queued) — [↑/↓] Select  [Del] Cancel  [Esc/q] Close ",
        app.remote_agent_state.queued_tasks.len()
    );
    let list = List::new(items).block(Block::default().borders(Borders::ALL).title(title));
    frame.render_widget(list, popup);
}

fn draw_workspace_modal(frame: &mut Frame, wm: &WorkspaceModalState, area: Rect) {
    let popup = centered_rect(72, 22, area);
    frame.render_widget(Clear, popup);

    match &wm.mode {
        WsModalMode::List => {
            let items: Vec<ListItem> = wm
                .workspaces
                .iter()
                .enumerate()
                .map(|(i, entry)| {
                    let ws = &entry.config;
                    let scope = match &entry.source {
                        crate::workspace::WorkspaceSource::ProjectFile(_) => "project",
                        crate::workspace::WorkspaceSource::GlobalRegistry { .. } => "global",
                        crate::workspace::WorkspaceSource::Cli => "cli",
                    };
                    let backend_str = match ws.backend {
                        WorkspaceBackendKind::Notes => ws
                            .notes
                            .as_ref()
                            .map(|n| format!("{}/edit/{}", n.url.trim_end_matches('/'), n.notebook))
                            .unwrap_or_else(|| "notes".to_string()),
                        WorkspaceBackendKind::Local => ws
                            .local
                            .as_ref()
                            .map(|l| format!("local:{}", l.path))
                            .unwrap_or_else(|| "local".to_string()),
                    };
                    let style = if i == wm.selected {
                        Style::default()
                            .bg(Color::Blue)
                            .fg(Color::White)
                            .add_modifier(Modifier::BOLD)
                    } else {
                        Style::default()
                    };
                    ListItem::new(format!("[{}] {}  ({})", scope, ws.name, backend_str))
                        .style(style)
                })
                .collect();
            let list =
                List::new(items).block(Block::default().borders(Borders::ALL).title(
                    " Workspaces  [Enter] Switch  [n] New  [e] Edit  [d] Delete  [Esc] Close ",
                ));
            frame.render_widget(list, popup);
        }
        WsModalMode::ConfirmDelete { name, source } => {
            let target = match source {
                crate::workspace::WorkspaceSource::ProjectFile(pf) => {
                    format!("project file {}", pf.display())
                }
                crate::workspace::WorkspaceSource::GlobalRegistry { path, .. } => {
                    format!("global list {}", path.display())
                }
                crate::workspace::WorkspaceSource::Cli => "current session".to_string(),
            };
            let lines = vec![
                Line::from(vec![
                    Span::raw("Remove workspace "),
                    Span::styled(
                        format!("\"{}\"", name),
                        Style::default()
                            .fg(Color::Yellow)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::raw(format!(" from {}?", target)),
                ]),
                Line::from(""),
                Line::from(Span::styled(
                    "Note: Actual work_dir files and remote rune notes notebooks will NOT be deleted.",
                    Style::default().fg(Color::DarkGray),
                )),
                Line::from(""),
                Line::from(Span::styled(
                    "[y / Enter] Delete   [n / Esc] Cancel",
                    Style::default().add_modifier(Modifier::BOLD),
                )),
            ];
            let widget = Paragraph::new(Text::from(lines))
                .block(
                    Block::default()
                        .borders(Borders::ALL)
                        .title(" Delete Workspace "),
                )
                .wrap(Wrap { trim: false });
            frame.render_widget(widget, popup);
        }
        WsModalMode::ConfirmAgentReload => {
            let lines = vec![
                Line::from(""),
                Line::from(Span::styled(
                    "Active or queued remote agent tasks exist.",
                    Style::default()
                        .fg(Color::Yellow)
                        .add_modifier(Modifier::BOLD),
                )),
                Line::from(""),
                Line::from("Applying the new [remote_agent] settings will abort the running"),
                Line::from("task and clear any queued prompts on this workspace."),
                Line::from(""),
                Line::from(Span::styled(
                    "[y / Enter] Apply & Abort   [n / Esc] Cancel",
                    Style::default().add_modifier(Modifier::BOLD),
                )),
            ];
            let widget = Paragraph::new(Text::from(lines))
                .block(
                    Block::default()
                        .borders(Borders::ALL)
                        .title(" Apply Agent Settings? "),
                )
                .wrap(Wrap { trim: false });
            frame.render_widget(widget, popup);
        }
        WsModalMode::Create => {
            const PREFIX_COLS: usize = 18; // "> " (2) + "{:<16}" (16)
            let inner_w = popup.width.saturating_sub(2) as usize;
            let value_max_w = inner_w.saturating_sub(PREFIX_COLS);
            let mut cursor_pos: Option<(u16, u16)> = None;

            let mut make_text_field = |label: &str, value: &str, field: CreateField| {
                let active = wm.active_field == field;
                let style = if active {
                    Style::default()
                        .fg(Color::Yellow)
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default()
                };
                let (shown, col) = if active {
                    let c = wm.active_cursor_clamped();
                    let (vis, col) = visible_text_window(value, c, value_max_w);
                    let row = wm.active_row_index() as u16;
                    let x = popup.x + 1 + PREFIX_COLS as u16 + col as u16;
                    let y = popup.y + 1 + row;
                    if y < popup.y + popup.height.saturating_sub(1) {
                        cursor_pos = Some((x.min(popup.x + popup.width.saturating_sub(2)), y));
                    }
                    (vis, col)
                } else {
                    let (vis, _) = visible_text_window(value, 0, value_max_w);
                    (vis, 0)
                };
                let _ = col;
                Line::from(vec![
                    Span::styled(if active { "> " } else { "  " }, style),
                    Span::styled(format!("{:<16}", label), style),
                    Span::raw(shown),
                ])
            };
            let make_toggle_field = |label: &str, value: &str, field: CreateField| {
                let active = wm.active_field == field;
                let style = if active {
                    Style::default()
                        .fg(Color::Yellow)
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default()
                };
                Line::from(vec![
                    Span::styled(if active { "> " } else { "  " }, style),
                    Span::styled(format!("{:<16}", label), style),
                    Span::raw(value.to_string()),
                ])
            };

            let backend_label = match wm.backend {
                WorkspaceBackendKind::Notes => "(•) rune notes  ( ) Local (Space to toggle)",
                WorkspaceBackendKind::Local => "( ) rune notes  (•) Local (Space to toggle)",
            };
            let mut lines = vec![
                make_text_field("Name:", &wm.name, CreateField::Name),
                make_text_field("Work Dir:", &wm.work_dir, CreateField::WorkDir),
                make_toggle_field("Store:", backend_label, CreateField::Backend),
            ];
            match wm.backend {
                WorkspaceBackendKind::Notes => {
                    lines.push(make_text_field(
                        "Server URL:",
                        &wm.notes_url,
                        CreateField::NotesUrl,
                    ));
                    lines.push(make_text_field(
                        "Notebook:",
                        &wm.notebook,
                        CreateField::Notebook,
                    ));
                    let enabled_label = if wm.agent_enabled {
                        "(•) On   ( ) Off (Space to toggle)"
                    } else {
                        "( ) On   (•) Off (Space to toggle)"
                    };
                    lines.push(make_toggle_field(
                        "Remote Agent:",
                        enabled_label,
                        CreateField::AgentEnabled,
                    ));
                    if wm.agent_enabled {
                        lines.push(make_text_field(
                            "Agent Name:",
                            &wm.agent_name,
                            CreateField::AgentName,
                        ));
                        lines.push(make_text_field(
                            "Description:",
                            &wm.agent_description,
                            CreateField::AgentDescription,
                        ));
                        let others_label = if wm.agent_allow_others {
                            "(•) Allow others  ( ) Owner only (Space)"
                        } else {
                            "( ) Allow others  (•) Owner only (Space)"
                        };
                        lines.push(make_toggle_field(
                            "Callers:",
                            others_label,
                            CreateField::AgentAllowOthers,
                        ));
                        let ai_label = if wm.agent_allow_ai {
                            "(•) Allow AI  ( ) No AI (Phase 2; prompt-inj risk)"
                        } else {
                            "( ) Allow AI  (•) No AI (Phase 2; Space)"
                        };
                        lines.push(make_toggle_field(
                            "Cloud AI:",
                            ai_label,
                            CreateField::AgentAllowAi,
                        ));
                        let timeout_field = make_text_field(
                            "Timeout (s):",
                            &wm.agent_task_timeout,
                            CreateField::AgentTaskTimeout,
                        );
                        if wm.agent_task_timeout.is_empty()
                            && wm.active_field != CreateField::AgentTaskTimeout
                        {
                            let mut spans = timeout_field.spans;
                            spans.push(Span::styled(
                                "(blank=120, 0=unlimited)",
                                Style::default().fg(Color::DarkGray),
                            ));
                            lines.push(Line::from(spans));
                        } else {
                            lines.push(timeout_field);
                        }
                    }
                }
                WorkspaceBackendKind::Local => {
                    lines.push(make_text_field(
                        "Local Path:",
                        &wm.local_path,
                        CreateField::LocalPath,
                    ));
                }
            }
            let save_label = match wm.save_target {
                crate::tui::app::SaveTarget::Project => {
                    "(•) Project (.rune/)  ( ) Global (~/.rune/) (Space)"
                }
                crate::tui::app::SaveTarget::Global => {
                    "( ) Project (.rune/)  (•) Global (~/.rune/) (Space)"
                }
            };
            lines.push(make_toggle_field(
                "Save to:",
                save_label,
                CreateField::SaveTarget,
            ));
            lines.push(Line::from(""));
            if let Some(ref err) = wm.error {
                lines.push(Line::from(Span::styled(
                    format!("  Error: {}", err),
                    Style::default().fg(Color::Red),
                )));
            }
            let is_edit = wm.editing_original.is_some();
            let title = if is_edit {
                " Edit Workspace "
            } else {
                " New Workspace "
            };
            let action_label = if is_edit { "Save" } else { "Create" };
            lines.push(Line::from(Span::styled(
                format!(
                    "  [Tab/↑/↓] Move  [←/→/Home/End] Cursor  [Space] Toggle  [Enter] {}",
                    action_label
                ),
                Style::default().fg(Color::DarkGray),
            )));
            let widget = Paragraph::new(Text::from(lines))
                .block(Block::default().borders(Borders::ALL).title(title));
            frame.render_widget(widget, popup);

            if let Some((x, y)) = cursor_pos {
                frame.set_cursor_position((x, y));
            }
        }
    }
}

fn draw_reconnect_modal(frame: &mut Frame, app: &App, area: Rect) {
    let popup = centered_rect(64, 11, area);
    frame.render_widget(Clear, popup);

    let (title, reason) = match &app.connection {
        ConnectionState::AuthRequired(m) => (" Authentication Required ", m.as_str()),
        ConnectionState::Disconnected(m) => (" Connection Failed ", m.as_str()),
        _ => (" Reconnect ", "server unavailable"),
    };
    let text = vec![
        Line::from(format!("Store:  {}", app.store_label)),
        Line::from(vec![
            Span::raw("Reason: "),
            Span::styled(reason.to_string(), Style::default().fg(Color::Red)),
        ]),
        Line::from(""),
        Line::from(Span::styled(
            "Local fallback is disabled to avoid split-brain with your remote notebook.",
            Style::default().fg(Color::Yellow),
        )),
        Line::from(""),
        Line::from(Span::styled(
            "[r] Retry   [l] Re-login hint   [w] Switch WS   [q] Quit",
            Style::default().add_modifier(Modifier::BOLD),
        )),
    ];
    let widget = Paragraph::new(Text::from(text))
        .block(Block::default().borders(Borders::ALL).title(title))
        .wrap(Wrap { trim: false });
    frame.render_widget(widget, popup);
}

fn draw_approval_modal(frame: &mut Frame, pending: &crate::tui::app::PendingApproval, area: Rect) {
    let popup = centered_rect(68, 12, area);
    frame.render_widget(Clear, popup);

    let args_pretty =
        serde_json::to_string_pretty(&pending.args).unwrap_or_else(|_| pending.args.to_string());
    let text = vec![
        Line::from(vec![
            Span::raw("Tool: "),
            Span::styled(
                pending.tool_name.clone(),
                Style::default()
                    .fg(Color::Yellow)
                    .add_modifier(Modifier::BOLD),
            ),
        ]),
        Line::from(""),
        Line::from(args_pretty),
        Line::from(""),
        Line::from(Span::styled(
            "[y] Allow once   [a] Allow always   [n / Esc] Deny",
            Style::default().add_modifier(Modifier::BOLD),
        )),
    ];
    let widget = Paragraph::new(Text::from(text))
        .block(
            Block::default()
                .borders(Borders::ALL)
                .title(" Tool Approval Required "),
        )
        .wrap(Wrap { trim: false });
    frame.render_widget(widget, popup);
}

fn draw_files_modal(frame: &mut Frame, fm: &crate::tui::app::FilesModalState, area: Rect) {
    let popup = centered_rect(60, 16, area);
    frame.render_widget(Clear, popup);

    let items: Vec<ListItem> = if fm.files.is_empty() {
        vec![ListItem::new("(no markdown files in this workspace)")]
    } else {
        fm.files
            .iter()
            .enumerate()
            .map(|(i, f)| {
                let style = if i == fm.selected {
                    Style::default()
                        .bg(Color::Blue)
                        .fg(Color::White)
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default()
                };
                ListItem::new(f.as_str()).style(style)
            })
            .collect()
    };
    let list = List::new(items).block(
        Block::default()
            .borders(Borders::ALL)
            .title(" Workspace Markdown  [Enter] @note  [e] $EDITOR  [Esc] Close "),
    );
    frame.render_widget(list, popup);
}

fn draw_model_picker_modal(
    frame: &mut Frame,
    app: &App,
    mp: &crate::tui::app::ModelPickerState,
    area: Rect,
) {
    let popup = centered_rect(72, 18, area);
    frame.render_widget(Clear, popup);

    let filtered = mp.filtered();
    let show_items =
        !filtered.is_empty() && !(mp.loading && mp.models.is_empty()) && mp.error.is_none();
    let title = if !show_items {
        if mp.filter.is_empty() {
            " Select Model  [Type] Filter  [Enter] Select  [Esc] Close ".to_string()
        } else {
            format!(
                " Select Model (filter: {})  [Enter] Select  [Esc] Close ",
                mp.filter
            )
        }
    } else if mp.filter.is_empty() {
        format!(
            " Select Model ({}/{})  [Type] Filter  [Enter] Select  [Esc] Close ",
            mp.selected.min(filtered.len() - 1) + 1,
            filtered.len()
        )
    } else {
        format!(
            " Select Model ({}/{}, filter: {})  [Enter] Select  [Esc] Close ",
            mp.selected.min(filtered.len() - 1) + 1,
            filtered.len(),
            mp.filter
        )
    };
    let items: Vec<ListItem> = if mp.loading && mp.models.is_empty() {
        vec![ListItem::new("Loading models from provider...")]
    } else if let Some(ref err) = mp.error {
        vec![ListItem::new(format!("Error: {}", err)).style(Style::default().fg(Color::Red))]
    } else if filtered.is_empty() {
        vec![ListItem::new("(no matching models)")]
    } else {
        filtered
            .iter()
            .enumerate()
            .map(|(i, m)| {
                let marker = if m.id == app.active_model {
                    "● "
                } else {
                    "  "
                };
                let cw = m
                    .context_window
                    .map(|v| format!("  ctx:{}", crate::tui::history::format_tokens(v)))
                    .unwrap_or_default();
                let style = if i == mp.selected {
                    Style::default()
                        .bg(Color::Blue)
                        .fg(Color::White)
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default()
                };
                ListItem::new(format!("{}{}{}", marker, m.id, cw)).style(style)
            })
            .collect()
    };
    let list = List::new(items).block(Block::default().borders(Borders::ALL).title(title));
    let visible_rows = popup.height.saturating_sub(2) as usize;
    if show_items {
        let len = filtered.len();
        let selected = mp.selected.min(len - 1);
        let max_offset = len.saturating_sub(visible_rows);
        let offset = selected.saturating_sub(visible_rows / 2).min(max_offset);
        let mut state = ListState::default()
            .with_selected(Some(selected))
            .with_offset(offset);
        frame.render_stateful_widget(list, popup, &mut state);

        if len > visible_rows && popup.height > 2 {
            let scrollbar = Scrollbar::new(ScrollbarOrientation::VerticalRight);
            let mut sb_state = ScrollbarState::new(max_offset.saturating_add(1)).position(offset);
            let sb_area = Rect::new(popup.x, popup.y + 1, popup.width, popup.height - 2);
            frame.render_stateful_widget(scrollbar, sb_area, &mut sb_state);
        }
    } else {
        frame.render_widget(list, popup);
    }
}

fn draw_thinking_picker_modal(
    frame: &mut Frame,
    app: &App,
    tp: &crate::tui::app::ThinkingPickerState,
    area: Rect,
) {
    let height = (tp.levels.len() as u16 + 4).clamp(7, 14);
    let popup = centered_rect(48, height, area);
    frame.render_widget(Clear, popup);

    let items: Vec<ListItem> = tp
        .levels
        .iter()
        .enumerate()
        .map(|(i, level)| {
            let marker = if *level == app.thinking_level {
                "● "
            } else {
                "  "
            };
            let style = if i == tp.selected {
                Style::default()
                    .bg(Color::Blue)
                    .fg(Color::White)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default()
            };
            ListItem::new(format!("{}{}", marker, level)).style(style)
        })
        .collect();
    let list = List::new(items).block(
        Block::default()
            .borders(Borders::ALL)
            .title(" Select Thinking Level  [Enter] Select  [Esc] Close "),
    );
    frame.render_widget(list, popup);
}

fn draw_help_modal(frame: &mut Frame, requested_scroll: u16, area: Rect) {
    const KEY_COL_W: usize = 18;
    let total_rows: usize = HELP_SECTIONS
        .iter()
        .enumerate()
        .map(|(i, s)| (if i > 0 { 1 } else { 0 }) + 1 + s.items.len())
        .sum();
    let desired_h = (total_rows as u16).saturating_add(2);
    let max_h = area.height.saturating_sub(2).max(8);
    let height = desired_h.min(max_h);
    let popup = centered_rect(76, height, area);
    frame.render_widget(Clear, popup);

    let inner_w = popup.width.saturating_sub(2) as usize;
    let inner_h = popup.height.saturating_sub(2) as usize;

    let mut lines: Vec<Line<'static>> = Vec::with_capacity(total_rows);
    for (idx, section) in HELP_SECTIONS.iter().enumerate() {
        if idx > 0 {
            lines.push(Line::from(""));
        }
        let accent = match section.accent {
            HelpAccent::Cyan => Color::Cyan,
            HelpAccent::Magenta => Color::Magenta,
            HelpAccent::Blue => Color::LightBlue,
            HelpAccent::Green => Color::Green,
            HelpAccent::Yellow => Color::Yellow,
            HelpAccent::Red => Color::LightRed,
        };
        let header_label = format!("▸ {} ", section.title);
        let label_w = Span::raw(&header_label).width();
        let rule_len = inner_w.saturating_sub(label_w + 1);
        lines.push(Line::from(vec![
            Span::styled(
                header_label,
                Style::default().fg(accent).add_modifier(Modifier::BOLD),
            ),
            Span::styled("─".repeat(rule_len), Style::default().fg(Color::DarkGray)),
        ]));

        let key_color = if section.key_is_command {
            accent
        } else {
            Color::Yellow
        };
        for &(key, desc) in section.items {
            lines.push(Line::from(vec![
                Span::raw("  "),
                Span::styled(
                    format!("{:<width$}", key, width = KEY_COL_W),
                    Style::default().fg(key_color).add_modifier(Modifier::BOLD),
                ),
                Span::styled(desc, Style::default().fg(Color::Gray)),
            ]));
        }
    }

    let max_scroll = lines.len().saturating_sub(inner_h) as u16;
    let scroll_y = requested_scroll.min(max_scroll);
    let title = if max_scroll > 0 {
        " Help  [↑↓/PgUp/PgDn] Scroll  [Esc / ?] Close "
    } else {
        " Help — Keybindings & Commands  [Esc / ?] Close "
    };
    let widget = Paragraph::new(Text::from(lines))
        .block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(Style::default().fg(Color::Cyan))
                .title(Span::styled(
                    title,
                    Style::default()
                        .fg(Color::Cyan)
                        .add_modifier(Modifier::BOLD),
                )),
        )
        .scroll((scroll_y, 0));
    frame.render_widget(widget, popup);

    if max_scroll > 0 && popup.height > 2 {
        let scrollbar = Scrollbar::new(ScrollbarOrientation::VerticalRight);
        let mut sb_state =
            ScrollbarState::new(max_scroll.saturating_add(1) as usize).position(scroll_y as usize);
        let sb_area = Rect::new(popup.x, popup.y + 1, popup.width, popup.height - 2);
        frame.render_stateful_widget(scrollbar, sb_area, &mut sb_state);
    }
}

/// Minimal `pulldown-cmark` renderer turning Markdown into styled `ratatui::text::Text`.
fn render_markdown(md: &str) -> Text<'static> {
    let parser = Parser::new(md);
    let mut lines: Vec<Line<'static>> = Vec::new();
    let mut cur: Vec<Span<'static>> = Vec::new();
    let mut bold = false;
    let mut italic = false;
    let mut in_heading = false;
    let mut in_code_block = false;
    let mut list_depth: usize = 0;

    for event in parser {
        match event {
            Event::Start(Tag::Heading { .. }) => {
                if !cur.is_empty() {
                    lines.push(Line::from(std::mem::take(&mut cur)));
                }
                in_heading = true;
            }
            Event::End(TagEnd::Heading(_)) => {
                in_heading = false;
                lines.push(Line::from(std::mem::take(&mut cur)));
            }
            Event::Start(Tag::List(_)) => {
                if !cur.is_empty() {
                    lines.push(Line::from(std::mem::take(&mut cur)));
                }
                list_depth += 1;
            }
            Event::End(TagEnd::List(_)) => {
                if !cur.is_empty() {
                    lines.push(Line::from(std::mem::take(&mut cur)));
                }
                list_depth = list_depth.saturating_sub(1);
            }
            Event::Start(Tag::Strong) => bold = true,
            Event::End(TagEnd::Strong) => bold = false,
            Event::Start(Tag::Emphasis) => italic = true,
            Event::End(TagEnd::Emphasis) => italic = false,
            Event::Start(Tag::CodeBlock(_)) => {
                in_code_block = true;
                if !cur.is_empty() {
                    lines.push(Line::from(std::mem::take(&mut cur)));
                }
            }
            Event::End(TagEnd::CodeBlock) => {
                in_code_block = false;
            }
            Event::Start(Tag::Item) => {
                if !cur.is_empty() {
                    lines.push(Line::from(std::mem::take(&mut cur)));
                }
                let indent = "  ".repeat(list_depth.saturating_sub(1));
                cur.push(Span::styled(
                    format!("{}• ", indent),
                    Style::default().fg(Color::Cyan),
                ));
            }
            Event::End(TagEnd::Item) | Event::End(TagEnd::Paragraph) => {
                if !cur.is_empty() {
                    lines.push(Line::from(std::mem::take(&mut cur)));
                }
            }
            Event::Code(code) => {
                cur.push(Span::styled(
                    code.to_string(),
                    Style::default().fg(Color::Cyan),
                ));
            }
            Event::Text(text) => {
                let mut style = Style::default();
                if in_heading {
                    style = style.fg(Color::Cyan).add_modifier(Modifier::BOLD);
                }
                if bold {
                    style = style.add_modifier(Modifier::BOLD);
                }
                if italic {
                    style = style.add_modifier(Modifier::ITALIC);
                }
                if in_code_block {
                    style = style.fg(Color::Green);
                }
                for (i, part) in text.split('\n').enumerate() {
                    if i > 0 {
                        lines.push(Line::from(std::mem::take(&mut cur)));
                    }
                    if !part.is_empty() {
                        cur.push(Span::styled(part.to_string(), style));
                    }
                }
            }
            Event::SoftBreak | Event::HardBreak => {
                lines.push(Line::from(std::mem::take(&mut cur)));
            }
            _ => {}
        }
    }
    if !cur.is_empty() {
        lines.push(Line::from(cur));
    }
    Text::from(lines)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;
    use tokio::sync::mpsc;

    #[test]
    fn test_rainbow_spans_preserves_text_and_animates() {
        let s0 = rainbow_spans("Rune TUI", 0.0);
        let s1 = rainbow_spans("Rune TUI", 1.5);
        assert_eq!(s0.len(), "Rune TUI".chars().count());
        let joined: String = s0.iter().map(|sp| sp.content.as_ref()).collect();
        assert_eq!(joined, "Rune TUI");
        assert_ne!(s0[0].style.fg, s0[3].style.fg);
        assert_ne!(s0[0].style.fg, s1[0].style.fg);
    }

    #[test]
    fn test_visible_text_window_handles_overflow_and_wide_chars() {
        let (vis, col) = visible_text_window("筆記本", "筆記本".len(), 20);
        assert_eq!(vis, "筆記本");
        assert_eq!(col, 6);

        let long = "/home/user/very/long/project/path/here";
        let (vis2, col2) = visible_text_window(long, long.len(), 15);
        assert!(col2 <= 14);
        assert!(vis2.ends_with("here"));
    }

    #[test]
    fn test_cursor_moves_into_workspace_modal_field() {
        let tmp = tempfile::tempdir().unwrap();
        let (cmd_tx, _cmd_rx) = mpsc::unbounded_channel();
        let (msg_tx, _msg_rx) = mpsc::unbounded_channel();
        let mut app = App::new(
            tmp.path().to_path_buf(),
            "model".to_string(),
            "low".to_string(),
            "allowlist".to_string(),
            vec![],
            cmd_tx,
            msg_tx,
        );
        app.global_workspaces_path = tmp.path().join("workspaces.toml");
        app.open_workspace_modal();
        if let Modal::WorkspaceManager(ref mut wm) = app.modal {
            wm.name = "筆記".to_string();
            wm.reset_cursor_to_end();
        }

        let backend = TestBackend::new(100, 30);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|f| {
                draw(f, &app);
            })
            .unwrap();

        let cursor = terminal.get_cursor_position().unwrap();
        let popup = centered_rect(72, 22, Rect::new(0, 0, 100, 30));
        // Focused row 0 (Name), prefix 18 cols + "筆記" width 4 cols
        assert_eq!(cursor.y, popup.y + 1);
        assert_eq!(cursor.x, popup.x + 1 + 18 + 4);
    }

    #[test]
    fn test_render_markdown_nested_bullets_separate_lines() {
        let md = "- outer:\n  - inner one\n  - inner two\n";
        let rendered = render_markdown(md);
        let texts: Vec<String> = rendered
            .lines
            .iter()
            .map(|l| l.spans.iter().map(|s| s.content.as_ref()).collect())
            .collect();
        assert_eq!(texts, vec!["• outer:", "  • inner one", "  • inner two"]);
    }

    #[test]
    fn test_draw_chat_scrolls_to_bottom_with_wrapped_lines() {
        let tmp = tempfile::tempdir().unwrap();
        let (cmd_tx, _cmd_rx) = mpsc::unbounded_channel();
        let (msg_tx, _msg_rx) = mpsc::unbounded_channel();
        let mut app = App::new(
            tmp.path().to_path_buf(),
            "model".to_string(),
            "low".to_string(),
            "allowlist".to_string(),
            vec![],
            cmd_tx,
            msg_tx,
        );
        app.entries.push(ChatEntry::User("長段落 ".repeat(40)));
        app.entries.push(ChatEntry::Assistant {
            content: "END_MARKER".to_string(),
            meta: None,
        });

        let backend = TestBackend::new(40, 12);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|f| {
                draw(f, &app);
            })
            .unwrap();

        let buf = terminal.backend().buffer();
        let screen: String = (0..12)
            .map(|y| {
                (0..40)
                    .map(|x| buf[(x, y)].symbol())
                    .collect::<Vec<_>>()
                    .join("")
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            screen.contains("END_MARKER"),
            "latest wrapped message must stay visible at bottom, got:\n{}",
            screen
        );
    }

    #[test]
    fn test_draw_chat_exact_bottom_with_50_mixed_cjk_and_tool_entries() {
        let tmp = tempfile::tempdir().unwrap();
        let (cmd_tx, _cmd_rx) = mpsc::unbounded_channel();
        let (msg_tx, _msg_rx) = mpsc::unbounded_channel();
        let mut app = App::new(
            tmp.path().to_path_buf(),
            "model".to_string(),
            "low".to_string(),
            "allowlist".to_string(),
            vec![],
            cmd_tx,
            msg_tx,
        );
        for i in 0..25 {
            app.entries.push(ChatEntry::User(format!(
                "問題 {} {}",
                i,
                "測試文字".repeat(8)
            )));
            app.entries.push(ChatEntry::Tool {
                name: "list_dir".to_string(),
                args_preview: "{\"path\":\".\"}".to_string(),
                done: true,
                is_error: false,
                output_preview: "\nAGENTS.md\nCargo.toml\nsrc/\ntests/\nweb/".to_string(),
            });
            app.entries.push(ChatEntry::Assistant {
                content: format!(
                    "- 外層 {}:\n  - 內層 longwordwithoutspaces{}",
                    i,
                    "x".repeat(50)
                ),
                meta: Some(crate::tui::history::TurnMeta {
                    tokens_in: 100,
                    tokens_out: 20,
                    ..Default::default()
                }),
            });
        }
        app.entries.push(ChatEntry::Assistant {
            content: "FINAL_LINE_MARKER".to_string(),
            meta: None,
        });

        let backend = TestBackend::new(60, 20);
        let mut terminal = Terminal::new(backend).unwrap();
        let mut max_scroll = 0;
        terminal
            .draw(|f| {
                max_scroll = draw(f, &app);
            })
            .unwrap();
        assert!(max_scroll > 50);

        let buf = terminal.backend().buffer();
        let screen: String = (0..20)
            .map(|y| {
                (0..60)
                    .map(|x| buf[(x, y)].symbol())
                    .collect::<Vec<_>>()
                    .join("")
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            screen.contains("FINAL_LINE_MARKER"),
            "FINAL_LINE_MARKER missing at bottom of 25-turn transcript:\n{}",
            screen
        );
    }

    #[test]
    fn test_model_picker_scrolls_to_selected_item() {
        let tmp = tempfile::tempdir().unwrap();
        let (cmd_tx, _cmd_rx) = mpsc::unbounded_channel();
        let (msg_tx, _msg_rx) = mpsc::unbounded_channel();
        let mut app = App::new(
            tmp.path().to_path_buf(),
            "model-35".to_string(),
            "low".to_string(),
            "allowlist".to_string(),
            vec![],
            cmd_tx,
            msg_tx,
        );
        let models: Vec<crate::provider::ModelInfo> = (0..40)
            .map(|i| crate::provider::ModelInfo {
                id: format!("model-{:02}", i),
                provider: Some("test".to_string()),
                context_window: Some(32000),
                reasoning_efforts: vec![],
                supported_endpoints: vec![],
            })
            .collect();
        app.modal = Modal::ModelPicker(crate::tui::app::ModelPickerState {
            loading: false,
            filter: String::new(),
            models,
            selected: 35,
            error: None,
        });

        let backend = TestBackend::new(100, 24);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|f| {
                draw(f, &app);
            })
            .unwrap();

        let buf = terminal.backend().buffer();
        let screen: String = (0..24)
            .map(|y| {
                (0..100)
                    .map(|x| buf[(x, y)].symbol())
                    .collect::<Vec<_>>()
                    .join("")
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            screen.contains("model-35"),
            "selected model-35 not visible:\n{}",
            screen
        );
        assert!(
            screen.contains("(36/40)"),
            "position indicator (36/40) missing:\n{}",
            screen
        );
        assert!(
            !screen.contains("model-00"),
            "model-00 should have scrolled out of view:\n{}",
            screen
        );
    }

    #[test]
    fn test_dynamic_input_height_and_no_hint_line() {
        let tmp = tempfile::tempdir().unwrap();
        let (cmd_tx, _cmd_rx) = mpsc::unbounded_channel();
        let (msg_tx, _msg_rx) = mpsc::unbounded_channel();
        let mut app = App::new(
            tmp.path().to_path_buf(),
            "model".to_string(),
            "low".to_string(),
            "allowlist".to_string(),
            vec![],
            cmd_tx,
            msg_tx,
        );

        let backend = TestBackend::new(80, 12);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|f| {
                draw(f, &app);
            })
            .unwrap();
        let buf = terminal.backend().buffer();
        let row_text = |y: u16| -> String { (0..80).map(|x| buf[(x, y)].symbol()).collect() };
        assert!(!row_text(9).contains("/ commands"));
        assert!(row_text(10).starts_with("> "));
        assert!(row_text(0).ends_with(" [allowlist] "));
        assert!(row_text(11).contains("[Ctrl+W] WS"));
        let cur = terminal.get_cursor_position().unwrap();
        assert_eq!((cur.x, cur.y), (2, 10));

        // 3-line input expands to 3 rows (rows 8, 9, 10) right above status bar (row 11)
        app.input = "a\nb\nc".to_string();
        app.cursor = app.input.len();
        terminal
            .draw(|f| {
                draw(f, &app);
            })
            .unwrap();
        let buf = terminal.backend().buffer();
        let row_text2 = |y: u16| -> String { (0..80).map(|x| buf[(x, y)].symbol()).collect() };
        assert!(row_text2(8).starts_with("> a"));
        assert!(row_text2(9).starts_with("  b"));
        assert!(row_text2(10).starts_with("  c"));
        assert!(row_text2(0).ends_with(" [allowlist] "));
        assert!(row_text2(11).contains("[Ctrl+W] WS"));
        let cur2 = terminal.get_cursor_position().unwrap();
        assert_eq!((cur2.x, cur2.y), (3, 10));
    }

    #[test]
    fn test_help_modal_includes_input_triggers() {
        let tmp = tempfile::tempdir().unwrap();
        let (cmd_tx, _cmd_rx) = mpsc::unbounded_channel();
        let (msg_tx, _msg_rx) = mpsc::unbounded_channel();
        let mut app = App::new(
            tmp.path().to_path_buf(),
            "model".to_string(),
            "low".to_string(),
            "allowlist".to_string(),
            vec![],
            cmd_tx,
            msg_tx,
        );
        app.modal = Modal::Help(0);

        let backend = TestBackend::new(90, 28);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|f| {
                draw(f, &app);
            })
            .unwrap();
        let buf = terminal.backend().buffer();
        let screen: String = (0..28)
            .map(|y| (0..90).map(|x| buf[(x, y)].symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(screen.contains("Input Triggers"));
        assert!(screen.contains("+skill"));
        assert!(screen.contains("@note:name"));
        assert!(screen.contains("▸ Navigation & Chat"));

        // Verify scrolled help modal reveals bottom sections cleanly
        app.modal = Modal::Help(u16::MAX);
        terminal
            .draw(|f| {
                draw(f, &app);
            })
            .unwrap();
        let buf2 = terminal.backend().buffer();
        let screen2: String = (0..28)
            .map(|y| (0..90).map(|x| buf2[(x, y)].symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(screen2.contains("Reconnect Modal"));
        assert!(screen2.contains("/quit"));
    }

    #[test]
    fn test_user_message_full_width_bg_and_no_rune_label() {
        let tmp = tempfile::tempdir().unwrap();
        let (cmd_tx, _cmd_rx) = mpsc::unbounded_channel();
        let (msg_tx, _msg_rx) = mpsc::unbounded_channel();
        let mut app = App::new(
            tmp.path().to_path_buf(),
            "model".to_string(),
            "low".to_string(),
            "allowlist".to_string(),
            vec![],
            cmd_tx,
            msg_tx,
        );
        app.entries.clear();
        app.entries.push(ChatEntry::User("hello".to_string()));
        app.entries.push(ChatEntry::Assistant {
            content: "world".to_string(),
            meta: None,
        });

        let backend = TestBackend::new(40, 10);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|f| {
                draw(f, &app);
            })
            .unwrap();

        let buf = terminal.backend().buffer();
        // row 0 = header, row 1 = chat top border, row 2 = user message, row 3 = blank, row 4 = assistant
        let user_row: String = (0..40).map(|x| buf[(x, 2)].symbol()).collect();
        assert!(user_row.starts_with("❯ hello"));
        assert_eq!(buf[(0, 2)].bg, USER_MSG_BG);
        assert_eq!(buf[(39, 2)].bg, USER_MSG_BG);

        let reply_row: String = (0..40).map(|x| buf[(x, 4)].symbol()).collect();
        assert!(reply_row.starts_with("world"));
        assert_ne!(buf[(0, 4)].bg, USER_MSG_BG);
    }

    #[test]
    fn test_header_policy_top_right_and_status_metrics_bottom_right() {
        let tmp = tempfile::tempdir().unwrap();
        let (cmd_tx, _cmd_rx) = mpsc::unbounded_channel();
        let (msg_tx, _msg_rx) = mpsc::unbounded_channel();
        let mut app = App::new(
            tmp.path().to_path_buf(),
            "gpt-4.1".to_string(),
            "low".to_string(),
            "allowlist".to_string(),
            vec![],
            cmd_tx,
            msg_tx,
        );
        app.store_label =
            "https://notes.example.com/edit/VeryLongNotebookNameForTesting".to_string();
        app.connection = ConnectionState::Connected;
        app.usage.tokens_in = 4100;
        app.usage.tokens_out = 310;
        app.usage.context_tokens = 3100;
        app.usage.context_window = 128000;
        app.provider_usage = Some(crate::provider::ProviderUsageStats {
            provider: "github-copilot".to_string(),
            plan_name: "Copilot Pro".to_string(),
            quota_percent_remaining: Some(82.4),
            quota_remaining: Some(247),
            quota_entitlement: Some(300),
            ..Default::default()
        });

        // Wide terminal: full hints on bottom-left, combined usage + Copilot quota on bottom-right
        let width: u16 = 120;
        let backend = TestBackend::new(width, 10);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|f| {
                draw(f, &app);
            })
            .unwrap();

        let buf = terminal.backend().buffer();
        let header: String = (0..width).map(|x| buf[(x, 0)].symbol()).collect();
        let status: String = (0..width).map(|x| buf[(x, 9)].symbol()).collect();
        assert!(
            header.ends_with(" [allowlist] "),
            "expected policy badge flush at top-right, got:\n{:?}",
            header
        );
        assert!(header.contains("ᚱᚢᚾᛖ"));
        assert_eq!(buf[(width - 2, 0)].fg, Color::Green);
        assert!(status.starts_with(" [Ctrl+W] WS"));
        assert!(
            status.ends_with(" in:4.1k out:310 ctx:3.1k/128k │ [⣿⣇] 247/300 (82%) "),
            "expected combined metrics flush at bottom-right, got:\n{:?}",
            status
        );
        assert_eq!(buf[(width - 2, 9)].fg, Color::Green);

        // 80-col running terminal: compact hint on bottom-left, combined metrics still intact on bottom-right
        app.running = true;
        let narrow_w: u16 = 80;
        let backend = TestBackend::new(narrow_w, 10);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|f| {
                draw(f, &app);
            })
            .unwrap();
        let buf = terminal.backend().buffer();
        let narrow_status: String = (0..narrow_w).map(|x| buf[(x, 9)].symbol()).collect();
        assert!(
            narrow_status.starts_with(" running... │ [?] Help"),
            "expected compact hint alongside running..., got:\n{:?}",
            narrow_status
        );
        assert!(
            narrow_status.ends_with(" in:4.1k out:310 ctx:3.1k/128k │ [⣿⣇] 247/300 (82%) "),
            "expected combined metrics intact on 80 cols, got:\n{:?}",
            narrow_status
        );

        // Policy badge colors
        let (_, confirm_style) = format_policy_badge("confirm");
        assert_eq!(confirm_style.fg, Some(Color::Yellow));
        let (_, unrestricted_style) = format_policy_badge("unrestricted");
        assert_eq!(unrestricted_style.fg, Some(Color::Red));
        assert!(unrestricted_style.add_modifier.contains(Modifier::BOLD));
    }

    #[test]
    fn test_header_copilot_quota_thresholds_and_provider_filter() {
        let cases = [
            (
                300,
                300,
                Some(100.0),
                "[⣿⣿] 300/300 (100%)",
                Color::Green,
                false,
            ),
            (
                270,
                300,
                Some(90.0),
                "[⣿⣧] 270/300 (90%)",
                Color::Green,
                false,
            ),
            (
                225,
                300,
                Some(75.0),
                "[⣿⡇] 225/300 (75%)",
                Color::Green,
                false,
            ),
            (150, 300, None, "[⣿⠀] 150/300 (50%)", Color::Yellow, false),
            (
                75,
                300,
                Some(25.0),
                "[⡇⠀] 75/300 (25%)",
                Color::Yellow,
                false,
            ),
            (45, 300, Some(15.0), "[⡄⠀] 45/300 (15%)", Color::Red, true),
            (0, 300, Some(0.0), "[⠀⠀] 0/300 (0%)", Color::Red, true),
        ];
        for (rem, ent, pct, expected_text, expected_color, expected_bold) in cases {
            let stats = crate::provider::ProviderUsageStats {
                provider: "github-copilot".to_string(),
                quota_percent_remaining: pct,
                quota_remaining: Some(rem),
                quota_entitlement: Some(ent),
                ..Default::default()
            };
            let (text, style) = format_copilot_quota_badge(&stats).unwrap();
            assert_eq!(text, expected_text);
            assert_eq!(style.fg, Some(expected_color));
            assert_eq!(style.add_modifier.contains(Modifier::BOLD), expected_bold);
        }

        let unlimited = crate::provider::ProviderUsageStats {
            provider: "github-copilot".to_string(),
            quota_percent_remaining: None,
            quota_remaining: Some(0),
            quota_entitlement: Some(0),
            details: Some(serde_json::json!({
                "quota_snapshots": {
                    "premium_interactions": {
                        "unlimited": true
                    }
                }
            })),
            ..Default::default()
        };
        assert!(format_copilot_quota_badge(&unlimited).is_none());

        let other = crate::provider::ProviderUsageStats {
            provider: "openrouter".to_string(),
            quota_percent_remaining: Some(80.0),
            quota_remaining: Some(800),
            quota_entitlement: Some(1000),
            ..Default::default()
        };
        assert!(format_copilot_quota_badge(&other).is_none());
    }

    #[test]
    fn test_autocomplete_scroll_window_keeps_selected_visible() {
        let backend = ratatui::backend::TestBackend::new(80, 14);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        let items: Vec<(String, String)> = (0..12)
            .map(|i| (format!("!cmd-{}", i), format!("!cmd-{}", i)))
            .collect();
        let ac = crate::tui::app::AutocompleteState {
            trigger: '!',
            query: String::new(),
            items,
            selected: 10,
            selection_touched: true,
            total_count: 12,
        };
        terminal
            .draw(|f| {
                let input_area = Rect::new(0, 11, 80, 3);
                draw_autocomplete(f, &ac, input_area);
            })
            .unwrap();
        let buf = terminal.backend().buffer();
        let mut all_text = String::new();
        for y in 0..14 {
            for x in 0..80 {
                all_text.push_str(buf[(x, y)].symbol());
            }
            all_text.push('\n');
        }
        assert!(
            all_text.contains("11/12"),
            "expected popup title with 11/12, got:\n{}",
            all_text
        );
        assert!(
            all_text.contains("!cmd-10"),
            "expected selected item !cmd-10 visible in window, got:\n{}",
            all_text
        );
        assert!(
            !all_text.contains("!cmd-0\n") && !all_text.contains("!cmd-0 "),
            "expected scrolled-out item !cmd-0 not visible, got:\n{}",
            all_text
        );
    }

    #[test]
    fn test_shell_entry_renders_multiline_and_no_history_badge() {
        let tmp = tempfile::tempdir().unwrap();
        let (cmd_tx, _cmd_rx) = tokio::sync::mpsc::unbounded_channel();
        let (msg_tx, _msg_rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = crate::tui::app::App::new(
            tmp.path().to_path_buf(),
            "test".to_string(),
            "low".to_string(),
            "allowlist".to_string(),
            vec![],
            cmd_tx,
            msg_tx,
        );
        app.entries.push(crate::tui::app::ChatEntry::Shell {
            id: 1,
            command: "printf 'l1\\nl2\\nl3\\n'".to_string(),
            output: "line-one\nline-two\nline-three\n".to_string(),
            done: true,
            exit_code: Some(0),
            duration_ms: 1200,
            record: false,
        });
        let backend = ratatui::backend::TestBackend::new(80, 20);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        terminal
            .draw(|f| {
                let _ = draw_chat(f, &app, Rect::new(0, 0, 80, 20));
            })
            .unwrap();
        let buf = terminal.backend().buffer();
        let rows: Vec<String> = (0..20)
            .map(|y| (0..80).map(|x| buf[(x, y)].symbol()).collect())
            .collect();
        let joined = rows.join("\n");
        assert!(joined.contains("[no-history]"), "got:\n{}", joined);
        assert!(joined.contains("1.2s"), "got:\n{}", joined);
        let r1 = rows.iter().position(|r| r.contains("line-one")).unwrap();
        let r2 = rows.iter().position(|r| r.contains("line-two")).unwrap();
        let r3 = rows.iter().position(|r| r.contains("line-three")).unwrap();
        assert_eq!(r2, r1 + 1);
        assert_eq!(r3, r2 + 1);
    }

    #[test]
    fn test_shell_entry_truncates_beyond_200_lines() {
        let tmp = tempfile::tempdir().unwrap();
        let (cmd_tx, _cmd_rx) = tokio::sync::mpsc::unbounded_channel();
        let (msg_tx, _msg_rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = crate::tui::app::App::new(
            tmp.path().to_path_buf(),
            "test".to_string(),
            "low".to_string(),
            "allowlist".to_string(),
            vec![],
            cmd_tx,
            msg_tx,
        );
        let output: String = (0..250).map(|i| format!("row-{}\n", i)).collect();
        app.entries.push(crate::tui::app::ChatEntry::Shell {
            id: 1,
            command: "seq 250".to_string(),
            output,
            done: true,
            exit_code: Some(0),
            duration_ms: 10,
            record: true,
        });
        let backend = ratatui::backend::TestBackend::new(80, 220);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        terminal
            .draw(|f| {
                let _ = draw_chat(f, &app, Rect::new(0, 0, 80, 220));
            })
            .unwrap();
        let buf = terminal.backend().buffer();
        let mut joined = String::new();
        for y in 0..220 {
            for x in 0..80 {
                joined.push_str(buf[(x, y)].symbol());
            }
            joined.push('\n');
        }
        assert!(
            joined.contains("... (50 more lines truncated)"),
            "expected truncation marker"
        );
        assert!(!joined.contains("row-249"), "expected row-249 truncated");
    }

    #[test]
    fn test_shell_entry_renders_streaming_output_while_running() {
        let tmp = tempfile::tempdir().unwrap();
        let (cmd_tx, _cmd_rx) = tokio::sync::mpsc::unbounded_channel();
        let (msg_tx, _msg_rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = crate::tui::app::App::new(
            tmp.path().to_path_buf(),
            "test".to_string(),
            "low".to_string(),
            "allowlist".to_string(),
            vec![],
            cmd_tx,
            msg_tx,
        );
        app.entries.push(crate::tui::app::ChatEntry::Shell {
            id: 1,
            command: "ping -c 3 localhost".to_string(),
            output: "live line 1\n".to_string(),
            done: false,
            exit_code: None,
            duration_ms: 0,
            record: true,
        });
        let backend = ratatui::backend::TestBackend::new(80, 12);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        terminal
            .draw(|f| {
                let _ = draw_chat(f, &app, Rect::new(0, 0, 80, 12));
            })
            .unwrap();
        let buf = terminal.backend().buffer();
        let rows: Vec<String> = (0..12)
            .map(|y| (0..80).map(|x| buf[(x, y)].symbol()).collect())
            .collect();
        let joined = rows.join("\n");
        assert!(joined.contains("[...]"), "got:\n{}", joined);
        assert!(joined.contains("live line 1"), "got:\n{}", joined);
        assert!(!joined.contains("└─"), "footer should wait until done");
        let line_y = rows.iter().position(|r| r.contains("live line 1")).unwrap();
        let text_x = rows[line_y].find("live line 1").unwrap() as u16;
        assert_eq!(buf[(text_x, line_y as u16)].fg, Color::Gray);
    }

    #[test]
    fn test_input_prompt_switches_to_bang_and_back_to_gt() {
        let row_text = |lines: &[Line<'static>]| -> String {
            lines[0].spans.iter().map(|s| s.content.as_ref()).collect()
        };

        // Empty input shows `> ` with cursor at col 2.
        let (lines, row, col) = layout_input("", 0, 80);
        assert_eq!(row_text(&lines), "> ");
        assert_eq!(lines[0].spans[0].style.fg, Some(Color::Cyan));
        assert_eq!((row, col), (0, 2));

        // Typing `!` replaces `> ` with `! ` (not `> !`) and keeps cursor at col 2.
        let (lines, row, col) = layout_input("!", 1, 80);
        assert_eq!(row_text(&lines), "! ");
        assert_eq!(lines[0].spans[0].style.fg, Some(Color::Yellow));
        assert_eq!((row, col), (0, 2));

        // Typing `!ls` shows `! ls` with cursor at col 4.
        let (lines, row, col) = layout_input("!ls", 3, 80);
        assert_eq!(row_text(&lines), "! ls");
        assert_eq!((row, col), (0, 4));

        // Deleting back through App::handle_key restores `> `.
        let tmp = tempfile::tempdir().unwrap();
        let (cmd_tx, _cmd_rx) = tokio::sync::mpsc::unbounded_channel();
        let (msg_tx, _msg_rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = crate::tui::app::App::new(
            tmp.path().to_path_buf(),
            "test".to_string(),
            "low".to_string(),
            "allowlist".to_string(),
            vec![],
            cmd_tx,
            msg_tx,
        );
        app.bang_history_path = tmp.path().join("bang.json");
        app.bang_history = crate::tui::bang_history::BangHistory::default();

        for ch in "!ls".chars() {
            app.handle_key(crossterm::event::KeyEvent::new(
                crossterm::event::KeyCode::Char(ch),
                crossterm::event::KeyModifiers::NONE,
            ));
        }
        assert_eq!(
            row_text(&layout_input(&app.input, app.cursor, 80).0),
            "! ls"
        );

        // Backspace s, l -> still `! `
        app.handle_key(crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Backspace,
            crossterm::event::KeyModifiers::NONE,
        ));
        app.handle_key(crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Backspace,
            crossterm::event::KeyModifiers::NONE,
        ));
        assert_eq!(row_text(&layout_input(&app.input, app.cursor, 80).0), "! ");

        // Backspace `!` -> back to `> `
        app.handle_key(crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Backspace,
            crossterm::event::KeyModifiers::NONE,
        ));
        let (lines, row, col) = layout_input(&app.input, app.cursor, 80);
        assert_eq!(row_text(&lines), "> ");
        assert_eq!(lines[0].spans[0].style.fg, Some(Color::Cyan));
        assert_eq!((row, col), (0, 2));
    }

    #[test]
    fn test_status_bar_hides_queue_count_when_empty_and_shows_when_nonempty() {
        use ratatui::backend::TestBackend;
        use ratatui::Terminal;
        let tmp = tempfile::tempdir().unwrap();
        let (cmd_tx, _cmd_rx) = tokio::sync::mpsc::unbounded_channel();
        let (msg_tx, _msg_rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = App::new(
            tmp.path().to_path_buf(),
            "test".to_string(),
            "low".to_string(),
            "allowlist".to_string(),
            vec![],
            cmd_tx,
            msg_tx,
        );
        app.remote_agent_state.active_name = Some("devbox".to_string());
        app.remote_agent_state.status = crate::tui::app::RemoteAgentConnStatus::Online;

        let render_bottom = |app: &App| -> String {
            let backend = TestBackend::new(100, 1);
            let mut terminal = Terminal::new(backend).unwrap();
            terminal
                .draw(|f| draw_status_bar(f, app, f.area()))
                .unwrap();
            let buf = terminal.backend().buffer();
            (0..100)
                .map(|x| buf[(x, 0)].symbol().to_string())
                .collect::<String>()
        };

        let empty_bar = render_bottom(&app);
        assert!(empty_bar.contains("W:devbox (idle)"));
        assert!(!empty_bar.contains("Queue"));

        app.remote_agent_state.queued_tasks = vec![
            crate::tui::app::QueuedTaskInfo {
                task_id: "t1".to_string(),
                session_id: "main".to_string(),
                caller: "alice".to_string(),
                origin: "human".to_string(),
                prompt_preview: "p1".to_string(),
                position: 1,
            },
            crate::tui::app::QueuedTaskInfo {
                task_id: "t2".to_string(),
                session_id: "main".to_string(),
                caller: "bob".to_string(),
                origin: "human".to_string(),
                prompt_preview: "p2".to_string(),
                position: 2,
            },
        ];
        let queued_bar = render_bottom(&app);
        assert!(queued_bar.contains("Queue (2)"));
    }
}
