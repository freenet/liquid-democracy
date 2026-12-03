//! ldctl: command-line client for the liquid-democracy dApp on Freenet.
//! Data you might want to pipe (a join code, a group link, a proposal id,
//! `show --json`) goes to stdout; progress and confirmations that are not
//! the answer go to stderr.

use anyhow::{anyhow, bail, Context, Result};
use clap::{Parser, Subcommand};
use ld_common::{GroupParams, GroupState, Vk, MAX_GROUP_NAME};
use ldctl::keys::KeyFile;
use ldctl::lookup::parse_vote;
use ldctl::node::{Node, DEFAULT_NODE};
use ldctl::ops::{self, Write};
use ldctl::render;
use rand::RngCore;
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[derive(Parser)]
#[command(
    name = "ldctl",
    version,
    about = "Liquid democracy on Freenet: command-line client"
)]
struct Cli {
    /// WebSocket API of the Freenet node to talk to.
    #[arg(long, global = true, env = "LDCTL_NODE", default_value = DEFAULT_NODE)]
    node: String,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Create or inspect a key file.
    Key {
        #[command(subcommand)]
        cmd: KeyCmd,
    },
    /// Create a group.
    Group {
        #[command(subcommand)]
        cmd: GroupCmd,
    },
    /// Print a group: members, delegations, proposals and results.
    Show {
        link: String,
        #[arg(long)]
        json: bool,
    },
    /// Admit a member using the join code they sent you (owner only).
    Admit {
        link: String,
        #[arg(long)]
        key: PathBuf,
        join_code: String,
    },
    /// Delegate your vote to a member (name or base58 key), or `none` to revoke.
    Delegate {
        link: String,
        #[arg(long)]
        key: PathBuf,
        target: String,
    },
    /// Create a proposal; prints its id.
    Propose {
        link: String,
        #[arg(long)]
        key: PathBuf,
        #[arg(long)]
        title: String,
        #[arg(long, default_value = "")]
        body: String,
    },
    /// Vote on a proposal (id or unique title prefix): yes, no or withdraw.
    Vote {
        link: String,
        #[arg(long)]
        key: PathBuf,
        proposal: String,
        choice: String,
    },
    /// Subscribe and print a one-line tally per proposal on every update.
    Watch { link: String },
    /// Print the BLAKE3 hash of the group's state bytes as this node holds them.
    StateHash { link: String },
}

#[derive(Subcommand)]
enum KeyCmd {
    /// Write a fresh secret key and display name; prints the join code.
    New {
        file: PathBuf,
        #[arg(long)]
        name: String,
    },
    /// Print the public key and join code of a key file.
    Show { file: PathBuf },
}

#[derive(Subcommand)]
enum GroupCmd {
    /// Create a group owned by this key; prints the group link.
    Create {
        #[arg(long)]
        key: PathBuf,
        #[arg(long)]
        name: String,
    },
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock before 1970")
        .as_millis() as u64
}

fn parse_link(link: &str) -> Result<GroupParams> {
    GroupParams::from_link(link).map_err(|e| anyhow!("{e}"))
}

async fn fetch_state(node: &mut Node, params: &GroupParams) -> Result<(GroupState, Vec<u8>)> {
    let bytes = node.get().await?;
    let state = GroupState::validate(params, &bytes).map_err(|e| {
        anyhow!("the node returned a state that does not verify for this group: {e}")
    })?;
    Ok((state, bytes))
}

/// GET, build the record, UPDATE, then re-GET until the record is present.
async fn write_record(
    node: &mut Node,
    params: &GroupParams,
    build: impl FnOnce(&GroupState) -> Result<Write, String>,
) -> Result<String> {
    let (state, _) = fetch_state(node, params).await?;
    let w = build(&state).map_err(|e| anyhow!("{e}"))?;
    node.update(w.delta.to_bytes())
        .await
        .context("the update was not accepted")?;
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let (after, _) = fetch_state(node, params).await?;
        if w.confirm.holds(&after) {
            return Ok(w.done);
        }
        if Instant::now() >= deadline {
            bail!(
                "the node accepted the update but the record is not in the state it returns \
                 ({:?}); the contract may have rejected it",
                w.confirm
            );
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

#[tokio::main]
async fn main() {
    if let Err(e) = run(Cli::parse()).await {
        eprintln!("error: {e:#}");
        std::process::exit(1);
    }
}

async fn run(cli: Cli) -> Result<()> {
    match cli.cmd {
        Cmd::Key {
            cmd: KeyCmd::New { file, name },
        } => {
            let k = KeyFile::generate(&name)?;
            k.save_new(&file)?;
            println!("{}", k.join_code());
        }
        Cmd::Key {
            cmd: KeyCmd::Show { file },
        } => {
            let k = KeyFile::load(&file)?;
            println!("name:      {}", k.name);
            println!("public key: {}", k.vk().to_base58());
            println!("join code: {}", k.join_code());
        }
        Cmd::Group {
            cmd: GroupCmd::Create { key, name },
        } => {
            let k = KeyFile::load(&key)?;
            let name = name.trim();
            if name.is_empty() || name.len() > MAX_GROUP_NAME {
                bail!("the group name must be 1 to {MAX_GROUP_NAME} bytes");
            }
            let mut nonce = [0u8; 16];
            rand::rngs::OsRng.fill_bytes(&mut nonce);
            let params = GroupParams {
                owner: Vk::from_signing_key(&k.key),
                nonce,
            };
            let state = GroupState::create(&params, &k.key, name, &k.name);
            let mut node = Node::connect(&cli.node, &params).await?;
            node.put(state.to_bytes())
                .await
                .context("the node did not store the group")?;
            let (back, _) = fetch_state(&mut node, &params).await?;
            if back.meta.name != name {
                bail!("the group was stored but reads back differently");
            }
            eprintln!("created group '{name}', owned by {}", k.name);
            println!("{}", params.to_link());
        }
        Cmd::Show { link, json } => {
            let params = parse_link(&link)?;
            let mut node = Node::connect(&cli.node, &params).await?;
            let (state, _) = fetch_state(&mut node, &params).await?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&render::show_json(&params, &state))?
                );
            } else {
                print!("{}", render::show_text(&params, &state));
            }
        }
        Cmd::StateHash { link } => {
            let params = parse_link(&link)?;
            let mut node = Node::connect(&cli.node, &params).await?;
            let bytes = node.get().await?;
            println!("{}", blake3::hash(&bytes).to_hex());
        }
        Cmd::Admit {
            link,
            key,
            join_code,
        } => {
            let params = parse_link(&link)?;
            let k = KeyFile::load(&key)?;
            let mut node = Node::connect(&cli.node, &params).await?;
            let done = write_record(&mut node, &params, |s| {
                ops::admit(&params, s, &k, &join_code)
            })
            .await?;
            println!("{done}");
        }
        Cmd::Delegate { link, key, target } => {
            let params = parse_link(&link)?;
            let k = KeyFile::load(&key)?;
            let mut node = Node::connect(&cli.node, &params).await?;
            let done = write_record(&mut node, &params, |s| {
                ops::delegate(&params, s, &k, &target, now_ms())
            })
            .await?;
            println!("{done}");
        }
        Cmd::Propose {
            link,
            key,
            title,
            body,
        } => {
            let params = parse_link(&link)?;
            let k = KeyFile::load(&key)?;
            let mut node = Node::connect(&cli.node, &params).await?;
            let mut id = None;
            let done = write_record(&mut node, &params, |s| {
                let (w, pid) = ops::propose(&params, s, &k, &title, &body, now_ms())?;
                id = Some(pid);
                Ok(w)
            })
            .await?;
            eprintln!("{done}");
            println!("{}", id.expect("set by the builder").to_base58());
        }
        Cmd::Vote {
            link,
            key,
            proposal,
            choice,
        } => {
            let params = parse_link(&link)?;
            let k = KeyFile::load(&key)?;
            let choice = parse_vote(&choice).map_err(|e| anyhow!("{e}"))?;
            let mut node = Node::connect(&cli.node, &params).await?;
            let done = write_record(&mut node, &params, |s| {
                ops::vote(&params, s, &k, &proposal, choice, now_ms())
            })
            .await?;
            println!("{done}");
        }
        Cmd::Watch { link } => {
            let params = parse_link(&link)?;
            let mut node = Node::connect(&cli.node, &params).await?;
            let (state, _) = fetch_state(&mut node, &params).await?;
            node.subscribe().await.context("could not subscribe")?;
            eprintln!("watching '{}' (Ctrl-C to stop)", state.meta.name);
            print_tallies(&state);
            loop {
                node.next_notification().await?;
                let (state, _) = fetch_state(&mut node, &params).await?;
                print_tallies(&state);
            }
        }
    }
    Ok(())
}

fn print_tallies(state: &GroupState) {
    if state.proposals.is_empty() {
        println!("(no proposals yet; {} members)", state.members.len());
    }
    for id in state.proposals.keys() {
        println!("{}", render::tally_line(state, id));
    }
    println!("--");
}
