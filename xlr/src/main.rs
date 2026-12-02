//! `xlr`: control a pro audio setup from the command line.
//!
//! Output is human-readable by default and stable JSON with `--json`, so
//! the same commands serve people and AI agents.

mod address;
mod check;
mod config;
mod control;
mod dante;
mod focusrite;
mod guide;
mod identity;
mod journal;
mod network;
mod pairing;
mod pipewire;
mod remote;
mod route;
mod scene;
mod setup;
mod studio;
mod tls;
mod trace;
mod trust;
mod ui;

use clap::{Parser, Subcommand};
use std::{
    net::{Ipv4Addr, SocketAddr},
    process::ExitCode,
    time::Duration,
};
use ui::{ColorChoice, Palette};

#[derive(Parser)]
#[command(version, about, long_about = None, styles = ui::clap_styles())]
struct Cli {
    /// IPv4 address of the local interface on the audio network. Defaults to
    /// the interface the OS would use for multicast.
    #[arg(long, global = true, env = "XLR_INTERFACE")]
    interface: Option<Ipv4Addr>,

    /// How long to listen for devices, in milliseconds.
    #[arg(long, global = true, default_value_t = 1500)]
    discovery_ms: u64,

    /// Per-request timeout for device queries, in milliseconds.
    #[arg(long, global = true, default_value_t = 500)]
    timeout_ms: u64,

    /// Emit JSON instead of text.
    #[arg(long, global = true)]
    json: bool,

    /// Control ANSI color output.
    #[arg(long, global = true, value_enum, default_value_t = ColorChoice::Auto)]
    color: ColorChoice,

    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Show the whole setup: Dante devices and routes, Focusrite
    /// interfaces on USB, and this host's PipeWire graph, labelled with
    /// your names.
    Status {
        /// Read only this machine, not the hosts in `xlr hosts`.
        #[arg(long)]
        local: bool,
    },
    /// Compare live hardware across hosts against declared names and
    /// expectations in `xlr.toml`.
    Check {
        /// Check only this machine, not the hosts in `xlr hosts`.
        #[arg(long)]
        local: bool,
    },
    /// Trace a signal path end to end across PipeWire, Dante, and Focusrite.
    ///
    /// Accepts a configured name, canonical address, `channel@device`, or
    /// PipeWire application stream name.
    Trace {
        /// Name, canonical address, `channel@device`, or PipeWire stream name.
        target: String,
        /// Trace only this machine, not the hosts in `xlr hosts`.
        #[arg(long)]
        local: bool,
    },
    /// List your names and check each against live hardware.
    ///
    /// Names are defined in `$XLR_CONFIG` or `~/.config/xlr/xlr.toml`:
    ///
    ///   [devices]
    ///   scarlett = "focusrite/<serial>"
    ///
    ///   [names]
    ///   guitar = "focusrite/scarlett/input/1"
    ///   desktop-left = "dante/<device>/rx/Left"
    ///   mac-out-9 = "dante/<device>/tx/<channel>"
    Names,
    /// Print the agent workflow, canonical address grammar, command reference,
    /// and local names/guardrails in one call.
    AgentGuide,
    /// Route a receiver channel from a transmitter channel, or clear it.
    ///
    /// Each side may be one of your names, an address
    /// (`dante/<device>/rx/<channel>`), or `channel@device`. A receiver may
    /// also be given by number (`2@device`). The source must exist, the write
    /// is skipped when the route is already in place, and the result is read
    /// back.
    Route {
        /// The receiver to change, e.g. `desktop-left` or `Left@stage-box`.
        receiver: String,
        /// The transmitter to route from, e.g. `mac-out-9` or `Mic 3@foh-rack`.
        #[arg(required_unless_present = "clear", conflicts_with = "clear")]
        source: Option<String>,
        /// Remove the receiver's subscription instead.
        #[arg(long)]
        clear: bool,
        /// Execute on a paired host instead of locally (requires `control` role).
        #[arg(long)]
        host: Option<String>,
        /// Show what would change without writing anything.
        #[arg(long)]
        dry_run: bool,
    },
    /// Set the default PipeWire output (sink) or input (source).
    ///
    /// Accepts a configured name (`desktop-out`), canonical address
    /// (`pipewire/sink/<node>`), or active PipeWire node name. Verifies
    /// read-back and journals the change for `xlr undo`.
    Default {
        /// Target sink or source name or address.
        target: String,
        /// Execute on a paired host instead of locally (requires `control` role).
        #[arg(long)]
        host: Option<String>,
        /// Show what would change without writing anything.
        #[arg(long)]
        dry_run: bool,
    },
    /// Revert the most recent change recorded in the host journal.
    Undo {
        /// Undo on a paired host instead of locally (requires `control` role).
        #[arg(long)]
        host: Option<String>,
        /// Show what would be undone without writing anything.
        #[arg(long)]
        dry_run: bool,
    },
    /// Show recent changes recorded in this host's journal.
    History {
        /// Maximum number of entries to show.
        #[arg(long, default_value_t = 20)]
        limit: usize,
    },
    /// Save the current studio routing and defaults to a TOML scene file.
    ///
    /// Pass a scene name (saved to `~/.config/xlr/scenes/<name>.toml`) or an
    /// explicit `.toml` path.
    Snapshot {
        /// Scene name or `.toml` file path.
        scene: String,
        /// Optional description stored in the scene file.
        #[arg(long)]
        description: Option<String>,
        /// Snapshot only this machine, not paired hosts.
        #[arg(long)]
        local: bool,
    },
    /// Apply a saved TOML scene across Dante routes and PipeWire defaults.
    ///
    /// Use `--dry-run` to preview the exact diff before changing anything.
    Apply {
        /// Scene name or `.toml` file path.
        scene: String,
        /// Show what would change without writing anything.
        #[arg(long)]
        dry_run: bool,
        /// Apply only local changes; skip remote hosts in the scene.
        #[arg(long)]
        local: bool,
    },
    /// List saved scenes in `~/.config/xlr/scenes/`.
    Scenes,
    /// Focusrite interfaces connected to this machine over USB.
    #[command(subcommand)]
    Focusrite(FocusriteCommand),
    /// Serve this host's hardware to paired machines.
    ///
    /// Other machines add this one with `xlr hosts add`, then you approve
    /// them here with `xlr peers approve`.
    Serve {
        /// Address and port to listen on.
        #[arg(long, default_value = "0.0.0.0:7373")]
        listen: SocketAddr,
    },
    /// Pair with another machine in both directions, with one approval.
    ///
    /// Pins the host, pre-approves it to read this machine, and asks it to
    /// pair. Approving on the host (`xlr peers approve <code>`) also adds this
    /// machine there as a host. Both machines should run `xlr serve`.
    Pair {
        /// Its address, e.g. `192.168.1.20`.
        address: String,
        /// A local alias; by default the host's own name (its `[host] name`).
        #[arg(long = "as")]
        alias: Option<String>,
        /// Expected fingerprint (from `xlr id` on that host).
        #[arg(long)]
        fingerprint: Option<String>,
        /// The port this machine's `xlr serve` listens on.
        #[arg(long, default_value_t = remote::DEFAULT_PORT)]
        port: u16,
        /// Stable address the host should use to reach this machine back
        /// (defaults to `[host] address` in xlr.toml, or the socket IP).
        #[arg(long)]
        advertise: Option<String>,
        /// What the host may do on this machine.
        #[arg(long, value_enum, default_value_t = RoleArg::Read)]
        grant: RoleArg,
    },
    /// Print this machine's name and identity fingerprint.
    Id,
    /// Paired hosts this machine talks to. Lists them, with pairing state,
    /// when given no subcommand.
    Hosts {
        #[command(subcommand)]
        command: Option<HostsCommand>,
    },
    /// Machines allowed to access this host. Lists approved and pending peers
    /// when given no subcommand.
    Peers {
        #[command(subcommand)]
        command: Option<PeersCommand>,
    },
}

#[derive(Subcommand)]
enum HostsCommand {
    /// Pin a host's identity and ask it to pair.
    Add {
        /// Its address, e.g. `192.168.1.20` or `mac-mini.local:7373`.
        address: String,
        /// A local alias; by default the host's own name (its `[host] name`).
        #[arg(long = "as")]
        alias: Option<String>,
        /// Expected fingerprint (from `xlr id` on that host). Without it, the
        /// first fingerprint seen is pinned and the pairing code confirms it.
        #[arg(long)]
        fingerprint: Option<String>,
    },
    /// Update a host's address while keeping its pinned fingerprint.
    SetAddress {
        /// The known host's name.
        name: String,
        /// Its new address, e.g. `desktop.taildc0632.ts.net`.
        address: String,
    },
    /// Forget a host.
    Remove { name: String },
}

#[derive(Subcommand)]
enum PeersCommand {
    /// Approve a pending pairing request by its code or fingerprint.
    Approve {
        /// The six-digit code, or a fingerprint prefix of 8+ digits.
        selector: String,
        /// What the peer may do.
        #[arg(long, value_enum, default_value_t = RoleArg::Read)]
        role: RoleArg,
    },
    /// Change an approved peer's role.
    Role {
        /// The peer's name or a fingerprint prefix of 8+ digits.
        selector: String,
        /// The new role to grant.
        #[arg(value_enum)]
        role: RoleArg,
    },
    /// Revoke an approved peer by name or fingerprint prefix.
    Remove { selector: String },
}

#[derive(Clone, Copy, clap::ValueEnum)]
enum RoleArg {
    /// Status and other reads.
    Read,
    /// Reads plus changes.
    Control,
}

#[derive(Subcommand)]
enum FocusriteCommand {
    /// List connected Focusrite devices without opening them.
    Identify,
    /// Read input and monitor switch settings (read-only). Focusrite
    /// Control must not be running.
    Status,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let err_ui = Palette::stderr(cli.color);
    match run(&cli) {
        Ok(code) => code,
        Err(error) => {
            eprintln!("{}", err_ui.error_line(&error.to_string()));
            ExitCode::FAILURE
        }
    }
}

fn run(cli: &Cli) -> Result<ExitCode, Box<dyn std::error::Error>> {
    let ui = Palette::stdout(cli.color);
    let err_ui = Palette::stderr(cli.color);
    if let Command::Focusrite(command) = &cli.command {
        return run_focusrite(cli, command, ui);
    }
    if matches!(&cli.command, Command::AgentGuide) {
        let config = config::Config::load()?;
        let doc = guide::build(&config);
        if cli.json {
            println!("{}", serde_json::to_string_pretty(&doc)?);
        } else {
            print!("{}", doc.render_styled(ui));
        }
        return Ok(ExitCode::SUCCESS);
    }
    if let Command::History { limit } = &cli.command {
        let home = remote::home()?;
        let entries = journal::recent(&home, *limit)?;
        if cli.json {
            println!("{}", serde_json::to_string_pretty(&entries)?);
        } else {
            print!("{}", journal::render_history(&entries, ui));
        }
        return Ok(ExitCode::SUCCESS);
    }
    if matches!(&cli.command, Command::Scenes) {
        let home = remote::home()?;
        let summaries = scene::list(&home)?;
        if cli.json {
            println!("{}", serde_json::to_string_pretty(&summaries)?);
        } else {
            print!("{}", scene::render_list(&summaries, ui));
        }
        return Ok(ExitCode::SUCCESS);
    }
    if let Some(message) = run_pairing(&cli.command, cli.json, ui)? {
        println!("{message}");
        return Ok(ExitCode::SUCCESS);
    }
    if let Command::Serve { listen } = cli.command {
        let home = remote::home()?;
        let identity = identity::Identity::load_or_create(&home)?;
        let control_home = home.clone();
        let configured_interface = cli.interface;
        let discovery = Duration::from_millis(cli.discovery_ms);
        let timeout = Duration::from_millis(cli.timeout_ms);
        let resolve_options = move || -> Result<dante::Options, String> {
            let interface = match configured_interface {
                Some(interface) => interface,
                None => network::default_interface().map_err(|error| error.to_string())?,
            };
            Ok(dante::Options {
                interface,
                discovery,
                timeout,
            })
        };
        remote::serve(
            listen,
            remote::Server {
                home,
                identity,
                status: Box::new(move || {
                    let config = config::Config::load()?;
                    let options = resolve_options()?;
                    serde_json::to_value(setup::read(&options, &config))
                        .map_err(|error| error.to_string())
                }),
                control: Some(Box::new(move |request, actor| {
                    let options = resolve_options()?;
                    control::serve_control(&options, &control_home, request, actor)
                })),
            },
        )?;
        return Ok(ExitCode::SUCCESS);
    }
    let config = config::Config::load()?;
    let interface = match cli.interface {
        Some(interface) => interface,
        None => network::default_interface()?,
    };
    let options = dante::Options {
        interface,
        discovery: Duration::from_millis(cli.discovery_ms),
        timeout: Duration::from_millis(cli.timeout_ms),
    };
    match cli.command {
        Command::Status { local } => {
            let home = if local { None } else { config::home() };
            let status = studio::read(|| setup::read(&options, &config), home.as_deref());
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&status)?);
            } else {
                print!("{}", status.render_styled(ui));
            }
            if status.has_errors() {
                eprintln!(
                    "{}",
                    err_ui.error_line("some devices could not be read; see the `error` fields")
                );
                return Ok(ExitCode::FAILURE);
            }
            Ok(ExitCode::SUCCESS)
        }
        Command::Check { local } => {
            let home = if local { None } else { config::home() };
            let status = studio::read(|| setup::read(&options, &config), home.as_deref());
            let report = check::evaluate(&status);
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                print!("{}", report.render_styled(ui));
            }
            Ok(if report.ok {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            })
        }
        Command::Trace { ref target, local } => {
            let home = if local { None } else { config::home() };
            let status = studio::read(|| setup::read(&options, &config), home.as_deref());
            let traced = trace::run(&status, target)?;
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&traced)?);
            } else {
                print!("{}", traced.render_styled(ui));
            }
            Ok(if traced.problems.is_empty() {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            })
        }
        Command::Names => {
            let checks = setup::check_names(&config, &setup::read(&options, &config));
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&checks)?);
            } else {
                print!("{}", setup::render_names(&checks, &config, ui));
            }
            Ok(if checks.iter().any(|check| check.state == "missing") {
                ExitCode::FAILURE
            } else {
                ExitCode::SUCCESS
            })
        }
        Command::Serve { .. }
        | Command::Focusrite(_)
        | Command::AgentGuide
        | Command::History { .. }
        | Command::Scenes
        | Command::Id
        | Command::Pair { .. }
        | Command::Hosts { .. }
        | Command::Peers { .. } => {
            unreachable!("handled above")
        }
        Command::Snapshot {
            ref scene,
            ref description,
            local,
        } => {
            let home = remote::home()?;
            let status = studio::read(
                || setup::read(&options, &config),
                if local { None } else { Some(home.as_path()) },
            );
            let report = scene::snapshot(&status, &home, scene, description.clone())?;
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                print!("{}", report.render_styled(ui));
            }
            Ok(ExitCode::SUCCESS)
        }
        Command::Apply {
            ref scene,
            dry_run,
            local,
        } => {
            let home = remote::home()?;
            let status = studio::read(
                || setup::read(&options, &config),
                if local { None } else { Some(home.as_path()) },
            );
            let report = scene::apply(
                &config,
                &home,
                &options,
                Some(&status),
                scene,
                dry_run,
                local,
            )?;
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                print!("{}", report.render_styled(ui));
            }
            Ok(if report.ok {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            })
        }
        Command::Route {
            ref receiver,
            ref source,
            clear: _,
            ref host,
            dry_run,
        } => {
            let outcome: route::Outcome = match host {
                Some(host_name) => {
                    let home = remote::home()?;
                    control::call_remote(
                        &home,
                        host_name,
                        &remote::Request::Route {
                            receiver: receiver.clone(),
                            source: source.clone(),
                            dry_run,
                        },
                    )?
                }
                None => control::route_local(
                    &options,
                    &config,
                    config::home().as_deref(),
                    "local",
                    receiver,
                    source.as_deref(),
                    dry_run,
                )?,
            };
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&outcome)?);
            } else {
                println!("{}", outcome.render_styled(ui));
            }
            Ok(if outcome.ok {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            })
        }
        Command::Default {
            ref target,
            ref host,
            dry_run,
        } => {
            let outcome: pipewire::DefaultOutcome = match host {
                Some(host_name) => {
                    let home = remote::home()?;
                    control::call_remote(
                        &home,
                        host_name,
                        &remote::Request::PipewireDefault {
                            target: target.clone(),
                            dry_run,
                        },
                    )?
                }
                None => control::pipewire_default_local(
                    &config,
                    config::home().as_deref(),
                    "local",
                    target,
                    dry_run,
                )?,
            };
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&outcome)?);
            } else {
                println!("{}", outcome.render_styled(ui));
            }
            Ok(if outcome.ok {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            })
        }
        Command::Undo { ref host, dry_run } => {
            let outcome: control::UndoOutcome = match host {
                Some(host_name) => {
                    let home = remote::home()?;
                    control::call_remote(&home, host_name, &remote::Request::Undo { dry_run })?
                }
                None => {
                    let home = remote::home()?;
                    control::undo_local(&options, &config, &home, dry_run)?
                }
            };
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&outcome)?);
            } else {
                println!("{}", outcome.render_styled(ui));
            }
            Ok(if outcome.ok {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            })
        }
    }
}

fn run_focusrite(
    cli: &Cli,
    command: &FocusriteCommand,
    ui: Palette,
) -> Result<ExitCode, Box<dyn std::error::Error>> {
    match command {
        FocusriteCommand::Identify => {
            let identities = focusrite::identify()?;
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&identities)?);
            } else {
                print!("{}", focusrite::render_identities(&identities, ui));
            }
            Ok(ExitCode::SUCCESS)
        }
        FocusriteCommand::Status => {
            let status = focusrite::status(Duration::from_millis(cli.timeout_ms));
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&status)?);
            } else {
                print!("{}", status.render_styled(ui));
            }
            Ok(if status.has_errors() {
                ExitCode::FAILURE
            } else {
                ExitCode::SUCCESS
            })
        }
    }
}

/// Runs identity and pairing commands, which need no network options.
fn run_pairing(command: &Command, json: bool, ui: Palette) -> Result<Option<String>, String> {
    let home = || remote::home();
    Ok(Some(match command {
        Command::Id => {
            let info = pairing::id_info(&home()?)?;
            if json {
                to_json(&info)?
            } else {
                pairing::render_id(&info, ui)
            }
        }
        Command::Pair {
            address,
            alias,
            fingerprint,
            port,
            advertise,
            grant,
        } => pairing::pair(
            &home()?,
            alias.as_deref(),
            address,
            fingerprint.as_deref(),
            *port,
            advertise.as_deref(),
            role(*grant),
        )?,
        Command::Hosts { command } => match command {
            None => {
                let entries = pairing::list_hosts_data(&home()?)?;
                if json {
                    to_json(&entries)?
                } else {
                    pairing::render_hosts(&entries, ui)
                }
            }
            Some(HostsCommand::Add {
                address,
                alias,
                fingerprint,
            }) => pairing::add_host(&home()?, alias.as_deref(), address, fingerprint.as_deref())?,
            Some(HostsCommand::SetAddress { name, address }) => {
                pairing::set_host_address(&home()?, name, address)?
            }
            Some(HostsCommand::Remove { name }) => pairing::remove_host(&home()?, name)?,
        },
        Command::Peers { command } => match command {
            None => {
                let peers = pairing::list_peers_data(&home()?)?;
                if json {
                    to_json(&peers)?
                } else {
                    pairing::render_peers(&peers, ui)
                }
            }
            Some(PeersCommand::Approve {
                selector,
                role: granted,
            }) => pairing::approve(&home()?, selector, role(*granted))?,
            Some(PeersCommand::Role {
                selector,
                role: granted,
            }) => pairing::set_peer_role(&home()?, selector, role(*granted))?,
            Some(PeersCommand::Remove { selector }) => pairing::remove_peer(&home()?, selector)?,
        },
        _ => return Ok(None),
    }))
}

fn to_json(value: &impl serde::Serialize) -> Result<String, String> {
    serde_json::to_string_pretty(value).map_err(|error| error.to_string())
}

fn role(arg: RoleArg) -> trust::Role {
    match arg {
        RoleArg::Read => trust::Role::Read,
        RoleArg::Control => trust::Role::Control,
    }
}
