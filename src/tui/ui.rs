use ratatui::layout::{Alignment, Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Block, Borders, Cell, Clear, Gauge, Paragraph, Row, Table, Tabs, Wrap,
};
use ratatui::Frame;

use crate::device::DeviceStatus;
use crate::scanner;
use crate::tui::{AppState, Tab, TransferDirection};

pub fn render(frame: &mut Frame<'_>, app: &mut AppState) {
    let area = frame.area();

    // Paint solid theme background.
    let bg_block = Block::default().style(
        Style::default()
            .bg(app.theme.background)
            .fg(app.theme.foreground),
    );
    frame.render_widget(bg_block, area);

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),
            Constraint::Length(3),
            Constraint::Min(6),
            Constraint::Length(4),
        ])
        .split(area);

    render_header(frame, chunks[0], app);
    render_tabs(frame, chunks[1], app);
    render_main(frame, chunks[2], app);
    render_footer(frame, chunks[3], app);

    if app.show_help {
        render_help_overlay(frame, area, app);
    }
}

fn render_header(frame: &mut Frame<'_>, area: Rect, app: &AppState) {
    let (badge_text, badge_color) = match &app.device_status {
        DeviceStatus::Connected(info) => {
            let display_name = crate::rtl::shape_for_terminal(&info.display_label());
            let label = if info.ios_version == "-" {
                format!(" {display_name} ")
            } else {
                format!(" {display_name} (iOS {}) ", info.ios_version)
            };
            (label, app.theme.success)
        }
        DeviceStatus::Untrusted { .. } => (" Untrusted — Tap Trust ".to_string(), app.theme.warning),
        DeviceStatus::NoDevice => (" No iPhone ".to_string(), app.theme.muted),
        DeviceStatus::MissingTools(_) => (" Missing Tools ".to_string(), app.theme.error),
    };

    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(app.theme.muted));
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Min(24), Constraint::Min(18)])
        .split(inner);

    let mut left_spans = vec![
        Span::styled(
            concat!(" COPYZER v", env!("CARGO_PKG_VERSION"), " "),
            Style::default()
                .fg(app.theme.accent)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw(" "),
        Span::styled(
            badge_text,
            Style::default()
                .bg(badge_color)
                .fg(app.theme.background)
                .add_modifier(Modifier::BOLD),
        ),
    ];
    if let Some(upd) = &app.update_available {
        left_spans.push(Span::raw(" "));
        left_spans.push(Span::styled(
            format!(" ↑ v{} (? update) ", upd.latest_version),
            Style::default()
                .bg(app.theme.warning)
                .fg(app.theme.background)
                .add_modifier(Modifier::BOLD),
        ));
    }
    let left = Line::from(left_spans);

    let label = if app.tab == Tab::SendToIphone {
        "From"
    } else {
        "Dest"
    };
    let right = if app.editing_dest {
        Line::from(Span::styled(
            format!("{label}: {}_ ", app.dest_input),
            Style::default()
                .fg(app.theme.accent)
                .add_modifier(Modifier::BOLD),
        ))
    } else {
        let path_str = if app.tab == Tab::SendToIphone {
            app.display_send_dir()
        } else {
            app.display_dest()
        };
        Line::from(vec![
            Span::styled(format!("{label}: "), Style::default().fg(app.theme.muted)),
            Span::styled(
                format!("{path_str} "),
                Style::default().fg(app.theme.foreground),
            ),
        ])
    };

    frame.render_widget(Paragraph::new(left), cols[0]);
    frame.render_widget(Paragraph::new(right).alignment(Alignment::Right), cols[1]);
}

fn render_tabs(frame: &mut Frame<'_>, area: Rect, app: &AppState) {
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(app.theme.muted));
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Min(40), Constraint::Length(38)])
        .split(inner);

    let titles = vec![
        "[1] Years & Months",
        "[2] Albums",
        "[3] DCIM Folders",
        "[4] Send to iPhone",
    ];
    let selected = match app.tab {
        Tab::YearsMonths => 0,
        Tab::Albums => 1,
        Tab::DcimFolders => 2,
        Tab::SendToIphone => 3,
    };

    let tabs = Tabs::new(titles)
        .select(selected)
        .style(Style::default().fg(app.theme.muted))
        .highlight_style(
            Style::default()
                .fg(app.theme.accent)
                .add_modifier(Modifier::BOLD),
        )
        .divider(Span::styled(" │ ", Style::default().fg(app.theme.muted)));
    frame.render_widget(tabs, cols[0]);

    let right_line = if let Some((rows, files, bytes)) = app.selection_summary() {
        let text = if app.tab == Tab::SendToIphone {
            format!("{rows} selected ")
        } else {
            format!(
                "{rows} selected · {files} files ({}) ",
                scanner::format_bytes(bytes)
            )
        };
        Line::from(Span::styled(
            text,
            Style::default()
                .fg(app.theme.success)
                .add_modifier(Modifier::BOLD),
        ))
    } else if app.tab == Tab::SendToIphone {
        if let Some(target) = app.active_shared_app() {
            let shaped_app = crate::rtl::shape_for_terminal(&target.display_name);
            Line::from(vec![
                Span::styled("Target: ", Style::default().fg(app.theme.muted)),
                Span::styled(
                    format!("Copyzer (via {shaped_app}) "),
                    Style::default()
                        .fg(app.theme.accent)
                        .add_modifier(Modifier::BOLD),
                ),
            ])
        } else {
            Line::default()
        }
    } else {
        Line::default()
    };

    frame.render_widget(
        Paragraph::new(right_line).alignment(Alignment::Right),
        cols[1],
    );
}

fn render_main(frame: &mut Frame<'_>, area: Rect, app: &mut AppState) {
    if app.tab == Tab::SendToIphone {
        render_send_main(frame, area, app);
        return;
    }

    let title = match app.tab {
        Tab::YearsMonths => " Years & Months ".to_string(),
        Tab::Albums => {
            if app.album_warning.is_some() {
                " Albums · unavailable ".to_string()
            } else {
                " Albums ".to_string()
            }
        }
        Tab::DcimFolders => " DCIM Folders ".to_string(),
        Tab::SendToIphone => unreachable!(),
    };

    let block = Block::default()
        .title(title)
        .borders(Borders::ALL)
        .border_style(Style::default().fg(app.theme.muted));

    let buckets = app.current_buckets();
    if buckets.is_empty() {
        let (msg, color) = empty_state_message(app);
        let paragraph = Paragraph::new(msg)
            .style(Style::default().fg(color))
            .alignment(Alignment::Center)
            .wrap(Wrap { trim: true })
            .block(block);
        frame.render_widget(paragraph, area);
        return;
    }

    let header = Row::new(vec![
        Cell::from("Sel"),
        Cell::from("Name"),
        Cell::from(Line::from("Files").alignment(Alignment::Right)),
        Cell::from(Line::from("Size").alignment(Alignment::Right)),
    ])
    .style(
        Style::default()
            .fg(app.theme.muted)
            .add_modifier(Modifier::BOLD),
    )
    .bottom_margin(0);

    let rows: Vec<Row<'_>> = buckets
        .iter()
        .map(|row| {
            let checked = app.is_selected(app.tab, &row.bucket.key);
            let checkbox = if checked { "[x]" } else { "[ ]" };
            let shaped_label = crate::rtl::shape_for_terminal(&row.bucket.label);
            let label = if row.indented {
                format!("  {shaped_label}")
            } else if app.tab == Tab::YearsMonths {
                format!("{shaped_label} (All)")
            } else {
                shaped_label
            };
            let count = format!("{} files", row.bucket.item_indices.len());
            let size = scanner::format_bytes(row.bucket.total_bytes);

            let check_style = if checked {
                Style::default()
                    .fg(app.theme.success)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(app.theme.muted)
            };

            Row::new(vec![
                Cell::from(checkbox).style(check_style),
                Cell::from(label).style(Style::default().fg(app.theme.foreground)),
                Cell::from(Line::from(count).alignment(Alignment::Right))
                    .style(Style::default().fg(app.theme.muted)),
                Cell::from(Line::from(size).alignment(Alignment::Right))
                    .style(Style::default().fg(app.theme.foreground)),
            ])
        })
        .collect();

    let table = Table::new(
        rows,
        [
            Constraint::Length(5),
            Constraint::Min(20),
            Constraint::Length(14),
            Constraint::Length(12),
        ],
    )
    .header(header)
    .block(block)
    .row_highlight_style(
        Style::default()
            .bg(app.theme.accent)
            .fg(app.theme.background)
            .add_modifier(Modifier::BOLD),
    )
    .highlight_symbol("▶ ");

    frame.render_stateful_widget(table, area, &mut app.table_state);
}

fn render_send_main(frame: &mut Frame<'_>, area: Rect, app: &mut AppState) {
    let title = format!(" Send to iPhone · {} ", app.display_send_dir());
    let block = Block::default()
        .title(title)
        .borders(Borders::ALL)
        .border_style(Style::default().fg(app.theme.muted));
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let sections = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(1), Constraint::Min(3)])
        .split(inner);

    let target_bar = match &app.device_status {
        DeviceStatus::Connected(_) => {
            if let Some(target) = app.active_shared_app() {
                let shaped_app = crate::rtl::shape_for_terminal(&target.display_name);
                Line::from(vec![
                    Span::styled(" Target: ", Style::default().fg(app.theme.muted)),
                    Span::styled(
                        format!("Copyzer (via {shaped_app})"),
                        Style::default()
                            .fg(app.theme.accent)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        format!(
                            "  ·  Files → On My iPhone → {shaped_app} → Copyzer  ·  Lossless  "
                        ),
                        Style::default().fg(app.theme.muted),
                    ),
                    Span::styled(
                        "[t switch app]",
                        Style::default().fg(app.theme.foreground),
                    ),
                ])
            } else {
                Line::from(Span::styled(
                    " No Files-visible apps found — install VLC, Chrome, or Documents on iPhone ",
                    Style::default().fg(app.theme.warning),
                ))
            }
        }
        DeviceStatus::Untrusted { .. } => Line::from(Span::styled(
            " Unlock iPhone and tap Trust to discover Files-visible apps ",
            Style::default().fg(app.theme.warning),
        )),
        DeviceStatus::NoDevice => Line::from(Span::styled(
            " Connect iPhone via USB to send files (you can still browse & select now) ",
            Style::default().fg(app.theme.muted),
        )),
        DeviceStatus::MissingTools(_) => Line::from(Span::styled(
            " Missing libimobiledevice / ifuse tools ",
            Style::default().fg(app.theme.error),
        )),
    };
    frame.render_widget(Paragraph::new(target_bar), sections[0]);

    if app.send_entries.is_empty() {
        let msg = format!(
            "\nNo media files or folders in {}.\n\nPress Backspace for parent folder or d to change folder.",
            app.display_send_dir()
        );
        let empty = Paragraph::new(msg)
            .style(Style::default().fg(app.theme.muted))
            .alignment(Alignment::Center)
            .wrap(Wrap { trim: true });
        frame.render_widget(empty, sections[1]);
        return;
    }

    let header = Row::new(vec![
        Cell::from("Sel"),
        Cell::from("Name"),
        Cell::from(Line::from("Type").alignment(Alignment::Right)),
        Cell::from(Line::from("Size").alignment(Alignment::Right)),
    ])
    .style(
        Style::default()
            .fg(app.theme.muted)
            .add_modifier(Modifier::BOLD),
    );

    let rows: Vec<Row<'_>> = app
        .send_entries
        .iter()
        .map(|entry| {
            let checked = app.send_selected.contains(&entry.path);
            let checkbox = if checked { "[x]" } else { "[ ]" };
            let shaped_name = crate::rtl::shape_for_terminal(&entry.name);
            let (name, name_style, size_text) = if entry.is_dir {
                (
                    format!("{shaped_name}/"),
                    Style::default()
                        .fg(app.theme.accent)
                        .add_modifier(Modifier::BOLD),
                    "—".to_string(),
                )
            } else {
                (
                    shaped_name,
                    Style::default().fg(app.theme.foreground),
                    scanner::format_bytes(entry.size),
                )
            };

            let check_style = if checked {
                Style::default()
                    .fg(app.theme.success)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(app.theme.muted)
            };

            Row::new(vec![
                Cell::from(checkbox).style(check_style),
                Cell::from(name).style(name_style),
                Cell::from(Line::from(entry.kind.as_str()).alignment(Alignment::Right))
                    .style(Style::default().fg(app.theme.muted)),
                Cell::from(Line::from(size_text).alignment(Alignment::Right))
                    .style(Style::default().fg(app.theme.foreground)),
            ])
        })
        .collect();

    let table = Table::new(
        rows,
        [
            Constraint::Length(5),
            Constraint::Min(20),
            Constraint::Length(14),
            Constraint::Length(12),
        ],
    )
    .header(header)
    .row_highlight_style(
        Style::default()
            .bg(app.theme.accent)
            .fg(app.theme.background)
            .add_modifier(Modifier::BOLD),
    )
    .highlight_symbol("▶ ");

    frame.render_stateful_widget(table, sections[1], &mut app.table_state);
}

fn spinner_frame(tick: usize) -> &'static str {
    const FRAMES: &[&str] = &["⣾", "⣽", "⣻", "⢿", "⡿", "⣟", "⣯", "⣷"];
    FRAMES[tick % FRAMES.len()]
}

fn animated_wave_bar(tick: usize, width: usize) -> String {
    let mut bar = String::with_capacity(width * 3);
    let head = tick % width;
    for i in 0..width {
        let dist = head.abs_diff(i).min(width - head.abs_diff(i));
        if dist <= 3 {
            bar.push('█');
        } else if dist <= 6 {
            bar.push('▓');
        } else if dist <= 9 {
            bar.push('▒');
        } else {
            bar.push('░');
        }
    }
    bar
}

fn empty_state_message(app: &AppState) -> (String, ratatui::style::Color) {
    if app.is_refreshing() {
        let spin = spinner_frame(app.anim_tick);
        let wave = animated_wave_bar(app.anim_tick, 32);
        return (
            format!(
                "\n\n{spin}  {}\n\n[ {wave} ]\n\nIndexing media library — cached items load automatically on reconnect",
                crate::rtl::shape_for_terminal(&app.status_msg)
            ),
            app.theme.accent,
        );
    }
    match &app.device_status {
        DeviceStatus::MissingTools(tools) => (
            format!(
                "\nMissing tools: {} — install libimobiledevice & ifuse",
                tools.join(", ")
            ),
            app.theme.error,
        ),
        DeviceStatus::Untrusted { message, .. } => (
            format!("\n{message}\n\nUnlock iPhone, tap 'Allow' if asked to Allow Accessory to Connect, and tap 'Trust' on 'Trust This Computer?', then press r."),
            app.theme.warning,
        ),
        DeviceStatus::NoDevice => {
            let hint = if crate::device::is_apple_fastcharge_loaded() {
                "\nPlug in & unlock your iPhone, tap 'Allow' on 'Allow Accessory to Connect?', then press r.\n\n(Using a USB-A to USB-C cable? Run `sudo modprobe -r apple_mfi_fastcharge` if the port resets.)"
            } else {
                "\nPlug in & unlock your iPhone, tap 'Allow' on 'Allow Accessory to Connect?' and 'Trust This Computer?', then press r."
            };
            (hint.to_string(), app.theme.muted)
        }
        DeviceStatus::Connected(_) => {
            if app.tab == Tab::Albums {
                if let Some(warn) = &app.album_warning {
                    return (format!("\n{warn}"), app.theme.warning);
                }
            }
            ("\nNo media items found in DCIM/.".to_string(), app.theme.muted)
        }
    }
}

fn key_hint<'a>(key: &'a str, desc: &'a str, app: &AppState) -> Vec<Span<'a>> {
    vec![
        Span::styled(
            key,
            Style::default()
                .fg(app.theme.accent)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(format!(" {desc}  "), Style::default().fg(app.theme.muted)),
    ]
}

fn render_footer(frame: &mut Frame<'_>, area: Rect, app: &AppState) {
    let is_active = app.is_copying() || app.is_refreshing();
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(if is_active {
            app.theme.accent
        } else {
            app.theme.muted
        }));

    if let Some(progress) = &app.copy_progress {
        let done = progress.copied_files + progress.skipped_files;
        let done_bytes = progress.copied_bytes.saturating_add(progress.skipped_bytes);
        let ratio = if progress.total_bytes > 0 && done_bytes > 0 {
            (done_bytes as f64 / progress.total_bytes as f64).clamp(0.0, 1.0)
        } else if progress.total_files == 0 {
            1.0
        } else {
            (done as f64 / progress.total_files as f64).clamp(0.0, 1.0)
        };
        let speed_str = if progress.bytes_per_sec > 0 {
            format!(" @ {}/s", scanner::format_bytes(progress.bytes_per_sec))
        } else {
            String::new()
        };
        let spin = spinner_frame(app.anim_tick);
        let eta_str = format_eta(progress.eta_secs);
        let bytes_str = format!(
            "{} / {}",
            scanner::format_bytes(done_bytes),
            scanner::format_bytes(progress.total_bytes)
        );
        let title = if app.transfer_direction == Some(TransferDirection::SendToIphone) {
            " Sending to iPhone "
        } else {
            " Copying from iPhone "
        };
        let label = format!(
            "{spin} {done}/{} files ({bytes_str}){speed_str} · {eta_str} · {} · Esc/q Cancel",
            progress.total_files,
            crate::rtl::shape_for_terminal(&progress.current_file)
        );
        let gauge = Gauge::default()
            .block(block.title(title))
            .gauge_style(
                Style::default()
                    .fg(app.theme.accent)
                    .bg(app.theme.background)
                    .add_modifier(Modifier::BOLD),
            )
            .ratio(ratio)
            .label(label);
        frame.render_widget(gauge, area);
        return;
    }

    if app.is_refreshing() {
        let spin = spinner_frame(app.anim_tick);
        let wave = animated_wave_bar(app.anim_tick, 32);
        let mut line2 = vec![Span::styled(
            format!(" {wave} │ "),
            Style::default().fg(app.theme.accent),
        )];
        line2.extend(key_hint("q", "Quit", app));
        let lines = vec![
            Line::from(vec![
                Span::styled(
                    format!(" {spin} "),
                    Style::default()
                        .fg(app.theme.accent)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    crate::rtl::shape_for_terminal(&app.status_msg),
                    Style::default()
                        .fg(app.theme.foreground)
                        .add_modifier(Modifier::BOLD),
                ),
            ]),
            Line::from(line2),
        ];
        let footer = Paragraph::new(lines).block(block.title(" Loading Media Library "));
        frame.render_widget(footer, area);
        return;
    }

    if app.editing_dest {
        let mut hints = vec![Span::raw(" ")];
        hints.extend(key_hint("Enter", "Save", app));
        hints.extend(key_hint("Ctrl+U", "Clear", app));
        hints.extend(key_hint("Esc", "Cancel", app));
        let lines = vec![
            Line::from(vec![
                Span::styled(" Path: ", Style::default().fg(app.theme.muted)),
                Span::styled(
                    format!("{}_", app.dest_input),
                    Style::default()
                        .fg(app.theme.accent)
                        .add_modifier(Modifier::BOLD),
                ),
            ]),
            Line::from(hints),
        ];
        frame.render_widget(Paragraph::new(lines).block(block), area);
        return;
    }

    let dot_color = match &app.device_status {
        DeviceStatus::Connected(_) => app.theme.success,
        DeviceStatus::Untrusted { .. } => app.theme.warning,
        DeviceStatus::MissingTools(_) => app.theme.error,
        DeviceStatus::NoDevice => app.theme.muted,
    };

    let mut hints = vec![Span::raw(" ")];
    hints.extend(key_hint("?", "Help", app));
    hints.extend(key_hint("Space", "Select", app));
    hints.extend(key_hint("a", "All", app));
    if app.tab == Tab::SendToIphone {
        hints.extend(key_hint("←/→", "Folder", app));
        hints.extend(key_hint("t", "App", app));
        hints.extend(key_hint("s/Enter", "Send", app));
        hints.extend(key_hint("d", "Path", app));
    } else {
        hints.extend(key_hint("Enter", "Copy", app));
        hints.extend(key_hint("d", "Dest", app));
    }
    hints.extend(key_hint("r", "Refresh", app));
    hints.extend(key_hint("q", "Quit", app));

    let lines = vec![
        Line::from(vec![
            Span::styled(" ● ", Style::default().fg(dot_color)),
            Span::styled(
                crate::rtl::shape_for_terminal(&app.status_msg),
                Style::default().fg(app.theme.foreground),
            ),
        ]),
        Line::from(hints),
    ];
    frame.render_widget(Paragraph::new(lines).block(block), area);
}

fn render_help_overlay(frame: &mut Frame<'_>, area: Rect, app: &AppState) {
    let base_height = if app.update_available.is_some() { 20 } else { 18 };
    let width = 74.min(area.width.saturating_sub(2));
    let height = base_height.min(area.height.saturating_sub(2));
    let popup = centered_rect(width, height, area);
    frame.render_widget(Clear, popup);

    let mut help_lines = vec![
        Line::from(""),
        Line::from("  Tab / Shift+Tab / 1-4   Switch view (Years, Albums, DCIM, Send)"),
        Line::from("  Up/k, Down/j            Move cursor"),
        Line::from("  PgUp/PgDn, g/G          Jump page or top/bottom"),
        Line::from("  Space                   Toggle selection on highlighted row"),
        Line::from("  a                       Select all / none in current tab"),
        Line::from("  Enter / c               Copy selected (or open folder on Send)"),
        Line::from("  d                       Edit destination (or source on Send)"),
        Line::from("  r                       Refresh device & force full rescan"),
        Line::from("  Left/h/Bksp, Right/l    Parent / open folder (Send tab)"),
        Line::from("  t                       Switch target Files-visible app (Send tab)"),
        Line::from("  s                       Send selected files/folders (Send tab)"),
        Line::from("  ?                       Toggle this help overlay"),
        Line::from("  Ctrl+C / q / Esc        Cancel active transfer or quit"),
        Line::from(""),
        Line::from(Span::styled(
            "  Tip: Sent files land in Files → On My iPhone → <App> → Copyzer",
            Style::default().fg(app.theme.muted),
        )),
    ];
    if let Some(upd) = &app.update_available {
        help_lines.push(Line::from(""));
        help_lines.push(Line::from(Span::styled(
            format!("  Update v{}: {}", upd.latest_version, upd.update_command),
            Style::default()
                .fg(app.theme.warning)
                .add_modifier(Modifier::BOLD),
        )));
    }

    let help = Paragraph::new(help_lines)
        .style(
            Style::default()
                .bg(app.theme.background)
                .fg(app.theme.foreground),
        )
        .block(
            Block::default()
                .title(" Keyboard Shortcuts ")
                .borders(Borders::ALL)
                .border_style(Style::default().fg(app.theme.accent)),
        );
    frame.render_widget(help, popup);
}

fn centered_rect(width: u16, height: u16, area: Rect) -> Rect {
    let vertical = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Min(0),
            Constraint::Length(height),
            Constraint::Min(0),
        ])
        .split(area);

    Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Min(0),
            Constraint::Length(width),
            Constraint::Min(0),
        ])
        .split(vertical[1])[1]
}

fn format_eta(secs: Option<u64>) -> String {
    match secs {
        None => "estimating…".to_string(),
        Some(s) if s < 60 => format!("~{s} s left"),
        Some(s) if s < 3600 => format!("~{} min left", s.div_ceil(60)),
        Some(s) => format!("~{} h {} min left", s / 3600, s % 3600 / 60),
    }
}
