//! HermNIC TUI: pick a NIC, start a bound proxy on it, launch browsers through it.
//! Rust port of BindProxy.Tui (Terminal.Gui) on ratatui + crossterm.

use std::collections::HashMap;
use std::io;
use std::net::IpAddr;
use std::sync::Arc;
use std::time::Duration;

use hermnic_core::browsers::{detect_browsers, BrowserInfo};
use hermnic_core::format::{format_bits_per_second, format_bytes};
use hermnic_core::i18n::{current_lang, tr, tr1, tr2, try_set_lang, TextKey};
use hermnic_core::launch::{launch, ProfileMode};
use hermnic_core::nic::{usable_nics, NicInfo, NicKind};
use hermnic_core::session::SessionManager;
use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use crossterm::terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen};
use crossterm::ExecutableCommand;
use ratatui::backend::CrosstermBackend;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style, Stylize};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Block, Borders, Clear, List, ListItem, ListState, Paragraph, Wrap};
use ratatui::Terminal;

#[derive(PartialEq)]
enum Tab {
    Nics,
    Log,
}

struct DnsDialog {
    nic_index: usize,
    input: String,
    error: Option<String>,
}

struct App {
    manager: Arc<SessionManager>,
    nics: Vec<NicInfo>,
    browsers: Vec<BrowserInfo>,
    selected: usize,
    tab: Tab,
    profile_mode: ProfileMode,
    pending_dns: HashMap<String, IpAddr>,
    dialog: Option<DnsDialog>,
    toast: Option<String>,
    quit: bool,
}

impl App {
    fn new() -> App {
        App {
            manager: Arc::new(SessionManager::new()),
            nics: usable_nics(),
            browsers: detect_browsers(),
            selected: 0,
            tab: Tab::Nics,
            profile_mode: ProfileMode::Isolated,
            pending_dns: HashMap::new(),
            dialog: None,
            toast: None,
            quit: false,
        }
    }

    fn refresh(&mut self) {
        self.nics = usable_nics();
        self.browsers = detect_browsers();
        if self.selected >= self.nics.len() {
            self.selected = self.nics.len().saturating_sub(1);
        }
        self.toast = None;
    }

    fn selected_nic(&self) -> Option<&NicInfo> {
        self.nics.get(self.selected)
    }

    async fn ensure_session(&mut self, nic: &NicInfo) -> Option<Arc<hermnic_core::session::ProxySession>> {
        if let Some(existing) = self.manager.get_session(&nic.id) {
            return Some(existing);
        }
        let dns_override = self.pending_dns.get(&nic.id).copied();
        match self.manager.get_or_start(nic, dns_override).await {
            Ok(session) => {
                self.pending_dns.remove(&nic.id);
                Some(session)
            }
            Err(err) => {
                self.toast = Some(format!("{}: {err}", tr(TextKey::StartProxyFailedTitle)));
                None
            }
        }
    }

    async fn launch_browser(&mut self, browser_index: usize) {
        let Some(nic) = self.selected_nic().cloned() else { return };
        let Some(browser) = self.browsers.get(browser_index).cloned() else { return };
        // Check the profile-mode precondition before starting a proxy for nothing.
        if let Err(message) = hermnic_core::launch::ensure_launch_allowed(&browser, self.profile_mode) {
            self.toast = Some(message);
            return;
        }
        let Some(session) = self.ensure_session(&nic).await else { return };
        match launch(&browser, session.port(), &nic.id, self.profile_mode) {
            Ok(pid) => {
                session.add_launched_process(pid);
                self.toast = None;
            }
            Err(message) => {
                self.toast = Some(format!("{}: {message}", tr(TextKey::LaunchFailedTitle)));
            }
        }
    }

    async fn manual_start(&mut self) {
        let Some(nic) = self.selected_nic().cloned() else { return };
        self.ensure_session(&nic).await;
    }

    async fn stop_selected(&mut self) {
        let Some(nic) = self.selected_nic().cloned() else { return };
        self.manager.stop(&nic.id).await;
    }

    fn open_dns_dialog(&mut self) {
        let Some(nic) = self.selected_nic() else { return };
        let current = match self.manager.get_session(&nic.id) {
            Some(session) => session.dns_override(),
            None => self.pending_dns.get(&nic.id).copied(),
        };
        self.dialog = Some(DnsDialog {
            nic_index: self.selected,
            input: current.map(|ip| ip.to_string()).unwrap_or_default(),
            error: None,
        });
    }

    fn apply_dns_dialog(&mut self) {
        let Some(dialog) = self.dialog.as_mut() else { return };
        let trimmed = dialog.input.trim().to_string();
        let parsed: Option<IpAddr> = if trimmed.is_empty() {
            None
        } else {
            match trimmed.parse() {
                Ok(ip) => Some(ip),
                Err(_) => {
                    dialog.error = Some(tr1(TextKey::InvalidDnsMessage, &trimmed));
                    return;
                }
            }
        };
        let Some(nic) = self.nics.get(dialog.nic_index).cloned() else {
            self.dialog = None;
            return;
        };
        if let Some(session) = self.manager.get_session(&nic.id) {
            session.set_dns_override(parsed);
        } else {
            match parsed {
                Some(ip) => {
                    self.pending_dns.insert(nic.id.clone(), ip);
                }
                None => {
                    self.pending_dns.remove(&nic.id);
                }
            }
        }
        self.dialog = None;
    }
}

fn main() -> io::Result<()> {
    for arg in std::env::args().skip(1) {
        if let Some(code) = arg.strip_prefix("--lang=") {
            try_set_lang(code);
        }
    }
    // Also accept `--lang cs` split form.
    let args: Vec<String> = std::env::args().collect();
    if let Some(pos) = args.iter().position(|a| a == "--lang") {
        if let Some(code) = args.get(pos + 1) {
            try_set_lang(code);
        }
    }

    let runtime = tokio::runtime::Runtime::new()?;
    let _guard = runtime.enter();

    enable_raw_mode()?;
    io::stdout().execute(EnterAlternateScreen)?;
    let mut terminal = Terminal::new(CrosstermBackend::new(io::stdout()))?;

    let mut app = App::new();
    let result = run(&mut terminal, &mut app, &runtime);

    // Always stop sessions (closing ports) before leaving the alternate screen.
    runtime.block_on(app.manager.shutdown());

    disable_raw_mode()?;
    io::stdout().execute(LeaveAlternateScreen)?;
    result
}

fn run(
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    app: &mut App,
    runtime: &tokio::runtime::Runtime,
) -> io::Result<()> {
    while !app.quit {
        terminal.draw(|frame| draw(frame, app))?;
        if !event::poll(Duration::from_millis(200))? {
            continue; // tick redraw picks up connection/throughput changes
        }
        let Event::Key(key) = event::read()? else { continue };
        if key.kind != KeyEventKind::Press {
            continue;
        }

        if app.dialog.is_some() {
            handle_dialog_key(app, key.code);
            continue;
        }

        match key.code {
            KeyCode::Char('q') => app.quit = true,
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => app.quit = true,
            KeyCode::Char('r') | KeyCode::F(5) => app.refresh(),
            KeyCode::Char('l') => {
                app.tab = if app.tab == Tab::Log { Tab::Nics } else { Tab::Log };
            }
            KeyCode::Char('c') if app.tab == Tab::Log => app.manager.error_log().clear(),
            KeyCode::Up => app.selected = app.selected.saturating_sub(1),
            KeyCode::Down => {
                if app.selected + 1 < app.nics.len() {
                    app.selected += 1;
                }
            }
            KeyCode::Char('u') => {
                app.profile_mode = match app.profile_mode {
                    ProfileMode::Isolated => ProfileMode::UserDefault,
                    ProfileMode::UserDefault => ProfileMode::Isolated,
                };
            }
            KeyCode::Char('m') => runtime.block_on(app.manual_start()),
            KeyCode::Char('d') => app.open_dns_dialog(),
            KeyCode::Char('s') => runtime.block_on(app.stop_selected()),
            KeyCode::Char(c @ '1'..='9') => {
                let index = (c as usize) - ('1' as usize);
                runtime.block_on(app.launch_browser(index));
            }
            _ => {}
        }
    }
    Ok(())
}

fn handle_dialog_key(app: &mut App, code: KeyCode) {
    let Some(dialog) = app.dialog.as_mut() else { return };
    match code {
        KeyCode::Esc => app.dialog = None,
        KeyCode::Enter => app.apply_dns_dialog(),
        KeyCode::Backspace => {
            dialog.input.pop();
            dialog.error = None;
        }
        KeyCode::Char(c) if c.is_ascii_hexdigit() || c == '.' || c == ':' => {
            if dialog.input.len() < 45 {
                dialog.input.push(c);
                dialog.error = None;
            }
        }
        _ => {}
    }
}

fn draw(frame: &mut ratatui::Frame, app: &mut App) {
    let [header, body, footer] =
        Layout::vertical([Constraint::Length(2), Constraint::Min(3), Constraint::Length(1)])
            .areas(frame.area());

    let mode_label = match app.profile_mode {
        ProfileMode::Isolated => "isolated profile",
        ProfileMode::UserDefault => tr(TextKey::DefaultProfileButton),
    };
    let title = Line::from(vec![
        Span::styled(tr(TextKey::AppTitle), Style::new().bold().fg(Color::Cyan)),
        Span::raw("  ·  "),
        Span::raw(tr(TextKey::MainInstruction)),
        Span::raw("  ·  "),
        Span::styled(format!("[{mode_label}]"), Style::new().fg(Color::Yellow)),
    ]);
    frame.render_widget(Paragraph::new(title), header);

    match app.tab {
        Tab::Nics => draw_nics(frame, body, app),
        Tab::Log => draw_log(frame, body, app),
    }

    let mut help = String::from(
        "↑/↓ select · 1-9 launch browser · u profile mode · m manual · d DNS · s stop · l log · r refresh · q quit",
    );
    if let Some(toast) = &app.toast {
        help = toast.clone();
    }
    frame.render_widget(
        Paragraph::new(help).style(Style::new().fg(if app.toast.is_some() {
            Color::Red
        } else {
            Color::DarkGray
        })),
        footer,
    );

    if app.dialog.is_some() {
        draw_dns_dialog(frame, app);
    }
}

fn draw_nics(frame: &mut ratatui::Frame, area: Rect, app: &mut App) {
    if app.nics.is_empty() {
        frame.render_widget(
            Paragraph::new(tr(TextKey::NoUsableNicsDetected)).wrap(Wrap { trim: true }),
            area,
        );
        return;
    }

    let lang = current_lang();
    let items: Vec<ListItem> = app
        .nics
        .iter()
        .map(|nic| {
            let session = app.manager.get_session(&nic.id);
            let mut lines: Vec<Line> = Vec::new();

            let kind = match nic.kind {
                NicKind::Ethernet => tr(TextKey::NicKindEthernet),
                NicKind::Wireless => tr(TextKey::NicKindWireless),
                NicKind::Other => tr(TextKey::NicKindOtherConnection),
            };
            lines.push(Line::from(vec![
                Span::styled(nic.name.clone(), Style::new().bold()),
                Span::styled(format!("  ({kind})"), Style::new().fg(Color::DarkGray)),
            ]));

            let dns_text = describe_dns(nic, session.as_deref(), &app.pending_dns);
            let mut address_line = tr1(TextKey::Ipv4Label, &nic.ipv4_address.to_string());
            if let Some(v6) = nic.ipv6_address {
                address_line.push_str("   ");
                address_line.push_str(&tr1(TextKey::Ipv6Label, &v6.to_string()));
            }
            lines.push(Line::from(Span::raw(format!(
                "{}   {}",
                address_line,
                tr1(TextKey::DnsLabel, &dns_text)
            ))));

            match &session {
                Some(session) => {
                    let status = format!(
                        "{} · {} · {}",
                        tr1(TextKey::ProxyStatus, &session.proxy_url()),
                        tr1(TextKey::BrowsersCount, &session.launched_process_ids().len().to_string()),
                        tr1(TextKey::ConnectionsCount, &session.active_connections().to_string()),
                    );
                    lines.push(Line::from(Span::styled(status, Style::new().fg(Color::Green))));
                    lines.push(Line::from(Span::styled(
                        format!(
                            "{}   {}",
                            tr2(
                                TextKey::ThroughputRateLine,
                                &format_bits_per_second(session.received_bytes_per_second(), lang),
                                &format_bits_per_second(session.sent_bytes_per_second(), lang),
                            ),
                            tr2(
                                TextKey::ThroughputTotalLine,
                                &format_bytes(session.total_bytes_received(), lang),
                                &format_bytes(session.total_bytes_sent(), lang),
                            ),
                        ),
                        Style::new().fg(Color::DarkGray),
                    )));
                    if let Some(error) = session.last_error() {
                        lines.push(Line::from(Span::styled(
                            tr1(TextKey::ErrorStatus, &error),
                            Style::new().fg(Color::Red),
                        )));
                    }
                }
                None => {
                    let status = match app.pending_dns.get(&nic.id) {
                        Some(ip) => tr1(TextKey::PendingDns, &ip.to_string()),
                        None => tr(TextKey::Stopped).to_string(),
                    };
                    lines.push(Line::from(Span::styled(status, Style::new().fg(Color::DarkGray))));
                }
            }
            lines.push(Line::raw(""));
            ListItem::new(Text::from(lines))
        })
        .collect();

    let browsers_line = if app.browsers.is_empty() {
        tr(TextKey::NoChromiumDetectedManualAvailable).to_string()
    } else {
        app.browsers
            .iter()
            .enumerate()
            .map(|(i, b)| format!("{} {}", i + 1, b.name))
            .collect::<Vec<_>>()
            .join(" · ")
    };

    let [list_area, browsers_area] =
        Layout::vertical([Constraint::Min(3), Constraint::Length(1)]).areas(area);

    let mut state = ListState::default();
    state.select(Some(app.selected));
    frame.render_stateful_widget(
        List::new(items)
            .block(Block::default().borders(Borders::NONE))
            .highlight_style(Style::new().add_modifier(Modifier::REVERSED)),
        list_area,
        &mut state,
    );
    frame.render_widget(
        Paragraph::new(browsers_line).style(Style::new().fg(Color::Cyan)),
        browsers_area,
    );
}

fn describe_dns(
    nic: &NicInfo,
    session: Option<&hermnic_core::session::ProxySession>,
    pending: &HashMap<String, IpAddr>,
) -> String {
    let override_ip = match session {
        Some(session) => session.dns_override(),
        None => pending.get(&nic.id).copied(),
    };
    if let Some(ip) = override_ip {
        return tr1(TextKey::DnsOverrideSuffix, &ip.to_string());
    }
    if nic.dns_servers.is_empty() {
        return tr(TextKey::None).to_string();
    }
    nic.dns_servers
        .iter()
        .map(|ip| ip.to_string())
        .collect::<Vec<_>>()
        .join(", ")
}

fn draw_log(frame: &mut ratatui::Frame, area: Rect, app: &App) {
    let entries = app.manager.error_log().entries();
    let block = Block::default()
        .borders(Borders::TOP)
        .title(format!(" {} ({}) — c {} ", tr(TextKey::LogTab), entries.len(), tr(TextKey::ClearLog)));
    if entries.is_empty() {
        frame.render_widget(Paragraph::new(tr(TextKey::LogEmptyState)).block(block), area);
        return;
    }
    let items: Vec<ListItem> = entries
        .iter()
        .rev()
        .map(|entry| ListItem::new(format!("[{}] {}", entry.nic_name, entry.message)))
        .collect();
    frame.render_widget(List::new(items).block(block), area);
}

fn draw_dns_dialog(frame: &mut ratatui::Frame, app: &App) {
    let Some(dialog) = &app.dialog else { return };
    let Some(nic) = app.nics.get(dialog.nic_index) else { return };

    let area = centered_rect(frame.area(), 60, 8);
    frame.render_widget(Clear, area);
    let block = Block::default()
        .borders(Borders::ALL)
        .title(tr1(TextKey::DnsDialogTitle, &nic.name));

    let mut lines = vec![
        Line::raw(tr(TextKey::DnsDialogPrompt)),
        Line::raw(""),
        Line::from(vec![
            Span::raw("> "),
            Span::styled(format!("{}▏", dialog.input), Style::new().fg(Color::Yellow)),
        ]),
    ];
    if let Some(error) = &dialog.error {
        lines.push(Line::from(Span::styled(error.clone(), Style::new().fg(Color::Red))));
    }
    lines.push(Line::from(Span::styled(
        format!("Enter = {} · Esc = {}", tr(TextKey::Apply), tr(TextKey::Cancel)),
        Style::new().fg(Color::DarkGray),
    )));
    frame.render_widget(Paragraph::new(lines).block(block).wrap(Wrap { trim: true }), area);
}

fn centered_rect(area: Rect, width: u16, height: u16) -> Rect {
    let width = width.min(area.width);
    let height = height.min(area.height);
    Rect {
        x: area.x + (area.width - width) / 2,
        y: area.y + (area.height - height) / 2,
        width,
        height,
    }
}
