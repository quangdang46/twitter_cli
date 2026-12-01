//! `twr` — agent-first CLI for X/Twitter.
//!
//! Single-print-owner discipline (plan §5.1): the ONLY stdout prints of the
//! final envelope go through `emit` / `emit_yaml` below. Everything else is
//! stderr.

use clap::{CommandFactory, Parser, Subcommand};
use std::io::IsTerminal;
use twr_client::HttpTransport;
use twr_core::{decide, emit, ApplyInput, Envelope, Meta, OutputFormat, OutputOptions};

mod cli;
mod update;

#[derive(Parser)]
#[command(name = "twr", version, about = "Agent-first CLI for X/Twitter")]
struct Cli {
    /// Machine output as JSON.
    #[arg(long, global = true, env = "TWR_JSON")]
    json: bool,
    /// Machine output as YAML (auto when piped without a flag).
    #[arg(long, global = true, env = "TWR_YAML")]
    yaml: bool,
    /// Token-efficient TOON rendering of the same envelope (lists tabular).
    /// Errors always stay JSON/YAML, never TOON.
    #[arg(long, global = true, env = "TWR_TOON")]
    toon: bool,
    /// Strip heavy fields (profile images, media dims, expanded urls).
    #[arg(long, short = 'c', global = true, env = "TWR_COMPACT")]
    compact: bool,
    /// Show full tweet text in the human table (no 120-char truncation).
    #[arg(long, global = true, env = "TWR_FULL_TEXT")]
    full_text: bool,
    /// Project dotted-path fields, e.g. --fields id,text,author.screen_name.
    #[arg(long, global = true, env = "TWR_FIELDS")]
    fields: Option<String>,
    /// Trace id (auto-generated when omitted).
    #[arg(long, global = true, env = "TWR_TRACE_ID")]
    trace_id: Option<String>,
    /// Verbose diagnostics to stderr only (never stdout). Repeat for more detail.
    #[arg(long, short = 'v', global = true, action = clap::ArgAction::Count, env = "TWR_VERBOSE")]
    verbose: u8,
    /// Silence even warnings on stderr.
    #[arg(long, short = 'q', global = true, env = "TWR_QUIET")]
    quiet: bool,
    /// Disable colored output (also honors NO_COLOR).
    #[arg(long, global = true, env = "TWR_NO_COLOR")]
    no_color: bool,
    /// Request timeout override (seconds).
    #[arg(long, global = true, env = "TWR_TIMEOUT")]
    timeout: Option<u64>,
    /// Max retries override.
    #[arg(long, global = true, env = "TWR_MAX_RETRIES")]
    max_retries: Option<u32>,
    /// Execute a write for real (required for any mutation).
    #[arg(long, global = true, env = "TWR_APPLY")]
    apply: bool,
    /// Preview a write without touching the network.
    #[arg(long, global = true, env = "TWR_DRY_RUN")]
    dry_run: bool,
    /// Never prompt; ambiguous writes become exit 2.
    #[arg(long, global = true, env = "TWR_NO_INTERACTIVE")]
    no_interactive: bool,
    /// Write policy: read_only blocks all writes, engagement allows
    /// like/rt/follow/bookmark only, write (default) allows all gated writes.
    #[arg(long, global = true, env = "TWR_POLICY", default_value = "write")]
    policy: String,
    /// Human-table time display: relative|absolute|both (machine output
    /// always carries absolute created_at).
    #[arg(long, global = true, env = "TWR_TIME", default_value = "relative")]
    time: String,
    /// Access tier cap: syndication|guest|session (guest covers a narrow
    /// op set when full session auth is unavailable).
    #[arg(long, global = true, env = "TWR_TIER")]
    tier: Option<String>,
    /// Backend: cookie (default) or api-v2 (OAuth2, feature-gated P4).
    #[arg(long, global = true, env = "TWR_BACKEND", default_value = "cookie")]
    backend: String,

    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
#[allow(clippy::large_enum_variant)]
enum Command {
    /// Auth gate — always call this first.
    Status,
    /// Print the envelope schema for every command's `type`.
    Schema,
    /// List available commands and their envelope types.
    Commands,
    /// Show resolved query IDs per operation (baseline/cache/pinned).
    QueryIds,
    /// Run health checks: AUTH / CONFIG / QUERY_ID / TX_ID / TLS.
    Doctor {
        /// Re-anchor query IDs + transaction key from a live rescrape.
        #[arg(long)]
        refresh: bool,
        /// Live probe: real UserByScreenName call for HANDLE (needs session;
        /// explicit opt-in, touches x.com — this is the P0-4 validation).
        #[arg(long)]
        probe_user: Option<String>,
    },
    /// Manage credentials: login/logout/guide.
    Login {
        /// Paste a full cookie string (Method C).
        #[arg(long)]
        cookie: Option<String>,
        /// Print the 3-method auth guide (issue #46).
        #[arg(long)]
        guide: bool,
        /// Start OAuth2 api-v2 login (needs --client-id; opens browser URL).
        #[arg(long)]
        api_v2: bool,
        /// OAuth2 client ID (X developer app).
        #[arg(long, env = "TWR_CLIENT_ID")]
        client_id: Option<String>,
        /// Authorization code or full redirect URL from the api-v2
        /// authorize step — completes the PKCE exchange (bead p3c).
        #[arg(long)]
        code: Option<String>,
    },
    Logout,
    /// Search the local SQLite cache (FTS5, offline).
    CacheSearch {
        query: String,
        #[arg(long, short = 'n', default_value = "20")]
        max: usize,
    },
    /// Watchlist management.
    Watch {
        #[command(subcommand)]
        op: WatchOp,
    },
    /// Print shell completions (script to stdout, instructions to stderr).
    Completions {
        /// Shell: bash|zsh|fish|powershell|elvish.
        shell: String,
    },
    /// Self-update from GitHub releases: downloads the platform asset,
    /// verifies its .sha256 sidecar, and replaces the running binary.
    /// NOT an X write — ignores --policy, never touches auth/session.
    Update {
        /// Report whether an update is available without installing.
        #[arg(long)]
        check: bool,
        /// Pin a version x.y.z (default: latest release).
        #[arg(long)]
        version: Option<String>,
    },
    /// Serve the tool catalog over stdio (JSON-RPC MCP shape).
    Mcp,
    /// Post a tweet (needs --apply; --dry-run to preview).
    Post {
        text: String,
        /// Reply target tweet ID.
        #[arg(long)]
        reply_to: Option<String>,
        /// Attach images (repeatable, up to 4; jpeg/png/gif/webp, 5MB, or 15MB GIF).
        #[arg(long, short = 'i')]
        image: Vec<String>,
        /// Compress images to this max dimension (needs `compress` feature).
        #[arg(long)]
        compress: Option<u32>,
        /// Attach a video (mp4/mov/webm, 1 per post, ≤128MB).
        #[arg(long)]
        video: Option<String>,
        /// Alias for --video.
        #[arg(long)]
        file: Option<String>,
        /// Alt text for attached media.
        #[arg(long)]
        alt_text: Option<String>,
        /// Poll card URI (provisioned via twikit/tweety/X UI — native
        /// v11 create_card is UNCONFIRMED; see bead o1l.4.3 comment).
        /// Attached as `card_uri` on the CreateTweet variables.
        #[arg(long)]
        card_uri: Option<String>,
        /// Idempotency key (24h dedup window).
        #[arg(long)]
        idempotency_key: Option<String>,
    },
    /// Reply to a tweet.
    Reply {
        id: String,
        text: String,
        #[arg(long, short = 'i')]
        image: Vec<String>,
        /// Poll card URI (see Post --card-uri).
        #[arg(long)]
        card_uri: Option<String>,
        #[arg(long)]
        idempotency_key: Option<String>,
    },
    /// Quote a tweet.
    Quote {
        id: String,
        text: String,
        #[arg(long, short = 'i')]
        image: Vec<String>,
        /// Poll card URI (see Post --card-uri).
        #[arg(long)]
        card_uri: Option<String>,
        #[arg(long)]
        idempotency_key: Option<String>,
    },
    /// Edit a tweet's text (Premium-gated server-side; same CreateTweet
    /// op + edit_options, NOT a separate mutation — see bead o1l.4.2).
    Edit {
        id: String,
        text: String,
        #[arg(long)]
        idempotency_key: Option<String>,
    },
    /// List your DM conversations (1.1 REST, own model — see SKILL.md §6).
    DmList {
        #[arg(long)]
        cursor: Option<String>,
    },
    /// Read a DM conversation's message history.
    DmRead {
        conversation_id: String,
        #[arg(long)]
        cursor: Option<String>,
    },
    /// Send a DM. HIGHEST-SCRUTINY write in twr — requires --policy write
    /// explicitly (--policy engagement does NOT cover it), its own daily
    /// cap (TWR_DM_DAILY_BUDGET, default 10), no batch flag ever. Read
    /// SKILL.md §6 before using this for anything but a solicited reply.
    DmSend {
        user_id: String,
        text: String,
        #[arg(long)]
        idempotency_key: Option<String>,
    },
    /// Submit caller-observed timeline impression events to X (opt-in
    /// recommendation feedback, issue #20). Reads a JSON batch of event
    /// objects from --input <file> or stdin — twr never fabricates
    /// impressions; the caller measures real visibility/dwell. Requires
    /// --policy write and --apply (or --dry-run to preview). Events are
    /// passed through verbatim; optional `id`/`event_id` fields enable
    /// local duplicate suppression (7-day seen store).
    Impressions {
        /// JSON file with the event batch (`-` or omitted = stdin).
        #[arg(long)]
        input: Option<String>,
        /// Idempotency key (24h dedup window).
        #[arg(long)]
        idempotency_key: Option<String>,
    },
    /// Delete a tweet (always previews first, even with --apply).
    Delete {
        id: String,
        #[arg(long)]
        idempotency_key: Option<String>,
    },
    /// Like a tweet (alias: favorite).
    #[command(visible_alias = "favorite")]
    Like {
        id: String,
        #[arg(long)]
        idempotency_key: Option<String>,
    },
    /// Unlike (alias: unfavorite).
    #[command(visible_alias = "unfavorite")]
    Unlike {
        id: String,
        #[arg(long)]
        idempotency_key: Option<String>,
    },
    /// Retweet.
    Retweet {
        id: String,
        #[arg(long)]
        idempotency_key: Option<String>,
    },
    /// Unretweet.
    Unretweet {
        id: String,
        #[arg(long)]
        idempotency_key: Option<String>,
    },
    /// Bookmark.
    #[command(visible_alias = "favorite-board")]
    Bookmark {
        id: String,
        #[arg(long)]
        idempotency_key: Option<String>,
    },
    /// Unbookmark (alias: unbookmark alias `unfavorite-board`).
    #[command(visible_alias = "unfavorite-board")]
    Unbookmark {
        id: String,
        #[arg(long)]
        idempotency_key: Option<String>,
    },
    /// Follow a user (id or screen name).
    Follow {
        id: String,
        #[arg(long)]
        idempotency_key: Option<String>,
    },
    /// Unfollow a user (id or screen name).
    Unfollow {
        id: String,
        #[arg(long)]
        idempotency_key: Option<String>,
    },
    /// Mute a user, by id or screen name (self-only, invisible to the target).
    Mute {
        id: String,
        #[arg(long)]
        idempotency_key: Option<String>,
    },
    /// Unmute a user (id or screen name).
    Unmute {
        id: String,
        #[arg(long)]
        idempotency_key: Option<String>,
    },
    /// Block a user, by id or screen name (target-visible: they can detect it; also triggers
    /// X's own implicit unfollow-on-block — the response may say so).
    Block {
        id: String,
        #[arg(long)]
        idempotency_key: Option<String>,
    },
    /// Unblock a user (id or screen name).
    Unblock {
        id: String,
        #[arg(long)]
        idempotency_key: Option<String>,
    },
    /// Pin a tweet to your profile (X allows only ONE pinned tweet at a
    /// time — pinning a second tweet REPLACES the previous pin, it does not
    /// error; re-pinning the already-pinned tweet is a no-op success).
    Pin {
        id: String,
        #[arg(long)]
        idempotency_key: Option<String>,
    },
    /// Unpin your profile tweet (no-op success when nothing is pinned).
    Unpin {
        id: String,
        #[arg(long)]
        idempotency_key: Option<String>,
    },
    /// Create a list (write-tier only). Surfaces the new list_id in the
    /// envelope so an agent can script create-then-add-members.
    ListCreate {
        /// List name.
        name: String,
        /// Optional description.
        #[arg(long)]
        description: Option<String>,
        /// Private list (default: public).
        #[arg(long)]
        private: bool,
        #[arg(long)]
        idempotency_key: Option<String>,
    },
    /// Rename/redescribe/toggle-private a list (write-tier only). Resends
    /// all fields (partial-update semantics unconfirmed — see write.rs).
    ListEdit {
        id: String,
        /// New name (required — full resend, see above).
        #[arg(long)]
        name: String,
        /// New description (required — full resend, see above).
        #[arg(long)]
        description: String,
        /// Private list.
        #[arg(long)]
        private: bool,
        #[arg(long)]
        idempotency_key: Option<String>,
    },
    /// Delete a list (write-tier only, destructive — always previews first
    /// even with --apply, like tweet delete; deleting a nonexistent list
    /// reports not-found exit 3, and a delete-retry on an already-deleted
    /// list is a success, not a failure).
    ListDelete {
        id: String,
        #[arg(long)]
        idempotency_key: Option<String>,
    },
    /// Add ONE user to a list (engagement-tier; no batch flag — bulk adds
    /// are a spam-report vector, loop in the orchestrator instead).
    ListAddMember {
        /// List id (see `twr lists`).
        #[arg(long)]
        list_id: String,
        /// User id to add.
        #[arg(long)]
        user_id: String,
        #[arg(long)]
        idempotency_key: Option<String>,
    },
    /// Remove ONE user from a list (engagement-tier).
    ListRemoveMember {
        /// List id (see `twr lists`).
        #[arg(long)]
        list_id: String,
        /// User id to remove.
        #[arg(long)]
        user_id: String,
        #[arg(long)]
        idempotency_key: Option<String>,
    },
    /// Follow (subscribe to) someone else's list (engagement-tier).
    ListFollow {
        id: String,
        #[arg(long)]
        idempotency_key: Option<String>,
    },
    /// Unfollow (unsubscribe from) a list (engagement-tier).
    ListUnfollow {
        id: String,
        #[arg(long)]
        idempotency_key: Option<String>,
    },
    /// Pin a list to your sidebar (engagement-tier, cosmetic; the pinned-
    /// list limit is unconfirmed — documented when live-verified).
    ListPin {
        id: String,
        #[arg(long)]
        idempotency_key: Option<String>,
    },
    /// Unpin a list from your sidebar (engagement-tier, cosmetic).
    ListUnpin {
        id: String,
        #[arg(long)]
        idempotency_key: Option<String>,
    },
    /// Home/feed timeline.
    Feed {
        /// for-you or following.
        #[arg(long, short = 't', default_value = "for-you")]
        tab: String,
        #[arg(long, short = 'n')]
        max: Option<usize>,
        #[arg(long)]
        cursor: Option<String>,
        /// Score-based filtering (opt-in, off by default).
        #[arg(long, env = "TWR_FILTER")]
        filter: bool,
    },
    /// Bookmarks (own account).
    Bookmarks {
        #[arg(long, short = 'n')]
        max: Option<usize>,
        #[arg(long, env = "TWR_FILTER")]
        filter: bool,
        /// List bookmark folders instead of tweets (`bookmarks folders` in
        /// the Python original). Mutually exclusive with --folder.
        #[arg(long)]
        folders: bool,
        /// Fetch tweets from one bookmark folder by ID (mirrors Python
        /// `bookmarks folders <id>`). Mutually exclusive with --folders.
        #[arg(long)]
        folder: Option<String>,
        /// Only show folder tweets created on/after this date (YYYY-MM-DD).
        /// Client-side filter, mirroring Python's `_filter_tweets_since`.
        #[arg(long)]
        since: Option<String>,
    },
    /// Search with the full operator flags.
    Search {
        query: String,
        #[arg(long, short = 't', default_value = "Top")]
        tab: String,
        #[arg(long, short = 'n')]
        max: Option<usize>,
        #[arg(long)]
        from: Option<String>,
        #[arg(long)]
        to: Option<String>,
        #[arg(long)]
        lang: Option<String>,
        #[arg(long)]
        since: Option<String>,
        #[arg(long)]
        until: Option<String>,
        #[arg(long)]
        has: Vec<String>,
        #[arg(long)]
        exclude: Vec<String>,
        #[arg(long)]
        min_likes: Option<u64>,
        #[arg(long)]
        min_retweets: Option<u64>,
        #[arg(long)]
        cursor: Option<String>,
        #[arg(long, env = "TWR_FILTER")]
        filter: bool,
        /// v2 search scope: recent|all (api-v2 backend only).
        #[arg(long, env = "TWR_SCOPE", default_value = "recent")]
        scope: String,
    },
    /// Single tweet by ID or URL.
    Tweet {
        id: String,
        /// v2 reply scope: auto|recent|all (api-v2 backend only).
        #[arg(long, env = "TWR_REPLY_SCOPE", default_value = "auto")]
        reply_scope: String,
        /// Return the whole parsed TweetDetail page (all conversation posts +
        /// next cursor) instead of only the focal tweet. Cookie backend only.
        #[arg(long)]
        conversation: bool,
        /// Resume the conversation timeline at this cursor (--conversation).
        #[arg(long)]
        cursor: Option<String>,
    },
    /// Show the Nth item of the last list (`~/.twr/last.json`).
    Show {
        index: usize,
    },
    /// Long-form article by tweet ID or URL.
    Article {
        id: String,
        #[arg(long)]
        markdown: bool,
        #[arg(long, short = 'o')]
        output: Option<String>,
    },
    /// Tweets in a list timeline.
    List {
        id: String,
        #[arg(long, short = 'n')]
        max: Option<usize>,
        #[arg(long, env = "TWR_FILTER")]
        filter: bool,
    },
    /// Lists owned by a user id, or (with --member-of) lists they are a
    /// member of. Defaults to the authenticated account when no id is
    /// given (resolved via account/settings.json, same as bird's
    /// getCurrentUser); pass an explicit id to inspect another account.
    Lists {
        /// User id whose lists to enumerate (default: self).
        id: Option<String>,
        /// Enumerate memberships instead of owned lists.
        #[arg(long)]
        member_of: bool,
        #[arg(long, short = 'n')]
        max: Option<usize>,
    },
    /// Members of a list timeline.
    ListMembers {
        id: String,
        #[arg(long, short = 'n')]
        max: Option<usize>,
    },
    /// Mention notifications (tweets that mention you).
    Mentions {
        #[arg(long, short = 'n')]
        max: Option<usize>,
        #[arg(long)]
        cursor: Option<String>,
    },
    /// All notifications (likes/retweets/follows/quotes on your content).
    Notifications {
        #[arg(long, short = 'n')]
        max: Option<usize>,
        #[arg(long)]
        cursor: Option<String>,
    },
    /// User profile by handle or numeric user id.
    User {
        handle: String,
    },
    /// Recent posts by handle or numeric user id.
    UserPosts {
        handle: String,
        #[arg(long, short = 'n')]
        max: Option<usize>,
        #[arg(long, env = "TWR_FILTER")]
        filter: bool,
    },
    /// Posts + replies by handle or numeric user id (ungated replies-only tab).
    UserReplies {
        handle: String,
        #[arg(long, short = 'n')]
        max: Option<usize>,
        #[arg(long, env = "TWR_FILTER")]
        filter: bool,
    },
    /// Photo/video-only posts by handle or numeric user id (server-side filtered tab).
    UserMedia {
        handle: String,
        #[arg(long, short = 'n')]
        max: Option<usize>,
        #[arg(long, env = "TWR_FILTER")]
        filter: bool,
    },
    /// Own-account likes (X restricts this to self); handle or numeric user id.
    Likes {
        handle: String,
        #[arg(long, short = 'n')]
        max: Option<usize>,
        #[arg(long, env = "TWR_FILTER")]
        filter: bool,
    },
    /// Followers of a user id or screen name.
    Followers {
        /// Numeric user id, or a screen name (resolved to an id).
        id: String,
        #[arg(long, short = 'n')]
        max: Option<usize>,
        #[arg(long, env = "TWR_FILTER")]
        filter: bool,
        /// Resume from a previous call's `page.nextCursor`.
        #[arg(long)]
        cursor: Option<String>,
    },
    /// Accounts a user id or screen name follows.
    Following {
        /// Numeric user id, or a screen name (resolved to an id).
        id: String,
        #[arg(long, short = 'n')]
        max: Option<usize>,
        #[arg(long, env = "TWR_FILTER")]
        filter: bool,
        /// Resume from a previous call's `page.nextCursor`.
        #[arg(long)]
        cursor: Option<String>,
    },
    /// Today's headlines (trending-search fallback until the Search
    /// Navigation surface is reverse-engineered; issue #47).
    Headlines {
        /// Optional query (default: trending approximation).
        query: Option<String>,
        #[arg(long, short = 'n')]
        max: Option<usize>,
        #[arg(long, env = "TWR_FILTER")]
        filter: bool,
    },
    /// Run a read command once after a delay (one-shot, NOT cron).
    Future {
        /// Delay in seconds before running.
        #[arg(long, short = 'd')]
        delay_secs: u64,
        /// The read subcommand to run: feed|search|user|tweet.
        command: String,
        /// Arguments for the subcommand (e.g. search query or handle).
        args: Vec<String>,
    },
}

#[derive(clap::Subcommand)]
enum WatchOp {
    /// Add a handle to the watchlist.
    Add { handle: String },
    /// Remove a handle.
    Remove { handle: String },
    /// List watched handles.
    List,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    // Windows debug builds overflow the 1MB main-thread stack when clap
    // renders --help for the ~60-variant Command enum (bead twitter_cli-i8s:
    // pre-existing, release unaffected, RUST_MIN_STACK does not help since
    // tokio installs its own runtime threads but help-rendering happens on
    // the main thread before the runtime spins up). Parse inside an
    // explicitly large-stack thread so debug --help works everywhere; the
    // rest of main stays unchanged below.
    let parsed = std::thread::Builder::new()
        .name("twr-cli-parse".into())
        .stack_size(16 * 1024 * 1024)
        .spawn(Cli::try_parse)
        .expect("spawn cli-parse thread")
        .join()
        .expect("cli-parse thread");
    let cli = match parsed {
        Ok(cli) => cli,
        Err(err) => {
            // Usage errors are part of the envelope contract too (bead
            // 0p9): clap's message goes to stderr for humans, and stdout
            // still gets exactly one ok:false document.
            let code = err.exit_code();
            if code == 0 {
                // --help/--version: clap already rendered to stdout.
                let _ = err.print();
                std::process::exit(0);
            }
            let _ = err.print();
            let err_env: Envelope<serde_json::Value> = Envelope::err(twr_core::TwrError::new(
                twr_core::ErrorKind::UsagePolicyDenied,
                format!(
                    "invalid invocation: {}",
                    err.to_string().lines().next().unwrap_or("usage error")
                ),
            ))
            .with_meta(Meta::new(twr_core::new_trace_id()));
            emit(&err_env);
            std::process::exit(code.max(2));
        }
    };
    run(cli).await
}

/// Former `main` body: everything after CLI parsing.
async fn run(cli: Cli) -> anyhow::Result<()> {
    // REAL terminal detection (bead gtg): piped stdin must never count as
    // a TTY confirm, and piped stdout must auto-select the machine format.
    // Hardcoding `true` here made every write gate prompt-able through a
    // pipe (`echo yes | twr post x` executed) and kept YAML unreachable.
    let stdin_is_tty = std::io::stdin().is_terminal();
    let stdout_is_tty = std::io::stdout().is_terminal();
    let format = OutputFormat::resolve_full(cli.json, cli.yaml, cli.toon, stdout_is_tty);
    let mut opts = OutputOptions::new(cli.trace_id);
    opts.format = format;
    opts.compact = cli.compact;
    opts.fields = cli
        .fields
        .as_deref()
        .map(twr_core::parse_fields)
        .unwrap_or_default();
    opts.verbose = cli.verbose;
    opts.quiet = cli.quiet;
    opts.no_color = cli.no_color;
    opts.timeout_secs = cli.timeout;
    opts.max_retries = cli.max_retries;
    opts.apply = cli.apply;
    opts.dry_run = cli.dry_run;
    opts.no_interactive = cli.no_interactive;
    // Fail CLOSED on unparseable values (bead gtg): `unwrap_or_default()`
    // mapped ANY invalid --policy to Policy::Write (the #[default]) —
    // `--policy bogus --apply` was a silent write. Same for --time.
    opts.policy = match twr_core::Policy::parse(&cli.policy) {
        Some(p) => p,
        None => {
            let err = twr_core::TwrError::new(
                twr_core::ErrorKind::UsagePolicyDenied,
                format!(
                    "invalid --policy {:?} (expected read_only|engagement|write)",
                    cli.policy
                ),
            );
            emit_fail(&opts, err, 2);
            unreachable!("emit_fail exits the process")
        }
    };
    opts.time_mode = match twr_core::TimeMode::parse(&cli.time) {
        Some(t) => t,
        None => {
            let err = twr_core::TwrError::new(
                twr_core::ErrorKind::UsagePolicyDenied,
                format!(
                    "invalid --time {:?} (expected relative|absolute|both)",
                    cli.time
                ),
            );
            emit_fail(&opts, err, 2);
            unreachable!("emit_fail exits the process")
        }
    };
    opts.full_text = cli.full_text;
    opts.tier = cli.tier.clone();
    opts.backend = cli.backend.clone();

    // The decision table is live for every invocation: read commands ignore
    // it, write commands (3.4.3/3.4.4) call apply::decide. Referencing it
    // here keeps the module consumed from bead 3.4.1 onward.
    let _ = decide(&ApplyInput {
        apply: opts.apply,
        dry_run: opts.dry_run,
        no_interactive: opts.no_interactive,
        stdin_is_tty,
    });

    if opts.verbosity() >= 1 {
        eprintln!("twr trace_id={} command starting", opts.trace_id);
    }

    let cwd = std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(std::path::PathBuf::from);
    let (config, config_errors) = twr_config::load(&cwd, home.as_deref());
    if opts.log_warnings() {
        for err in &config_errors {
            eprintln!("twr config warning: {err}");
        }
    }

    // Issue #25: passive once-per-24h GitHub release check. Skipped for the
    // commands where a stderr notice or a GitHub round-trip is wrong:
    // `update` does its own fetch, `mcp` is a long-lived stdio server, and
    // `completions` is a pure offline render. TWR_NO_UPDATE_CHECK /
    // TWR_UPDATE_CHECK=0 opt out inside update::maybe_notify_update.
    let skip_update_check = matches!(
        &cli.command,
        Command::Update { .. } | Command::Mcp | Command::Completions { .. }
    );
    if !skip_update_check {
        update::maybe_notify_update(opts.quiet).await;
    }

    let kind: &'static str;
    let mut data: serde_json::Value;
    let mut exit_code = 0;
    // `twr status` reports `authenticated:false` as DATA (ok envelope) yet
    // still exits 77 per the documented contract (README/SKILL/PLAN §5.2) —
    // the answer succeeded, the session didn't. This flag keeps the ok
    // envelope while propagating the exit code (bead mew).
    let mut ok_despite_exit = false;

    match cli.command {
        Command::Status => {
            kind = "status";
            data = status_data(&opts);
            if data.get("authenticated").and_then(|v| v.as_bool()) == Some(false) {
                exit_code = 77;
                ok_despite_exit = true;
            }
        }
        Command::Schema => {
            kind = "schema";
            data = schema_data();
        }
        Command::Commands => {
            kind = "commands";
            data = commands_data();
        }
        Command::QueryIds => {
            kind = "query-ids";
            data = query_ids_data();
        }
        Command::Doctor {
            refresh,
            probe_user,
        } => {
            kind = "doctor";
            let (d, code) = doctor_data_probe(refresh, probe_user, &opts, &config).await;
            data = d;
            exit_code = code;
        }
        Command::Login {
            cookie,
            guide,
            api_v2,
            client_id,
            code,
        } => {
            kind = "auth";
            let (d, c) = login_data_v2aware(cookie, guide, api_v2, client_id, code, &opts).await;
            data = d;
            exit_code = c;
        }
        Command::Logout => {
            kind = "auth";
            let (d, code) = logout_data();
            data = d;
            exit_code = code;
        }
        Command::CacheSearch { query, max } => {
            kind = "tweet_list";
            let (d, code) = run_cache_search(&query, max);
            data = d;
            exit_code = code;
        }
        Command::Watch { op } => {
            kind = "watchlist";
            let (d, code) = run_watch(&opts, op);
            data = d;
            exit_code = code;
        }
        Command::Completions { shell } => {
            return run_completions(&shell);
        }
        Command::Update { check, version } => {
            kind = "update_result";
            let (d, code) = update::run_update(check, version).await;
            data = d;
            exit_code = code;
        }
        Command::Mcp => {
            // stdio loop: never returns until stdin closes. We are already
            // inside the tokio runtime (#[tokio::main]), so dispatch via
            // block_in_place on the current handle (calls are sequential).
            // MCP_SERVE_ACTIVE makes emit_fail return tuples instead of
            // printing/exiting, so tool failures surface as ok:false
            // envelopes inside the JSON-RPC result (bead mew).
            MCP_SERVE_ACTIVE.store(true, std::sync::atomic::Ordering::Relaxed);
            cli::mcp::serve_stdio(&|name, args| {
                tokio::task::block_in_place(|| {
                    tokio::runtime::Handle::current().block_on(mcp_invoke(name, args))
                })
            });
            return Ok(());
        }
        Command::Post {
            text,
            reply_to,
            image,
            compress,
            video,
            file,
            alt_text,
            card_uri,
            idempotency_key,
        } => {
            kind = "write_result";
            if compress.is_some() {
                data =
                    serde_json::json!({"error": "--compress needs the `compress` cargo feature"});
                exit_code = 2;
            } else if video.is_some() || file.is_some() {
                // Video goes through the normal cookie write path: the upload
                // stage in `run_post_write` handles `media_category=tweet_video`
                // + the async STATUS poll on `upload.twitter.com/i/...`
                // (issue #1). The official API v2 backend keeps its own path.
                let backend = twr_v2::Backend::parse(&opts.backend).unwrap_or_default();
                let (routed, _) = twr_v2::route("post", backend);
                if routed == twr_v2::Backend::ApiV2 {
                    let vpath = video.or(file);
                    let alt = alt_text.clone();
                    let (d, code) = run_post_write_v2(
                        &opts,
                        &config,
                        text,
                        reply_to,
                        vpath,
                        alt,
                        idempotency_key,
                    )
                    .await;
                    data = d;
                    exit_code = code;
                } else {
                    let vpath = video.or(file).unwrap_or_default();
                    let (d, code) = run_post_write(
                        &opts,
                        &config,
                        WriteArgs {
                            operation: "post",
                            text,
                            reply_to,
                            quote_id: None,
                            images: image,
                            video: Some(vpath),
                            card_uri,
                            edit_target: None,
                            idempotency_key,
                        },
                    )
                    .await;
                    data = d;
                    exit_code = code;
                }
            } else {
                // Text-only post: honor --backend api-v2 via POST /2/tweets
                // (bead 255) instead of silently falling back to cookies.
                // Cookie-only flags are rejected loudly, never dropped.
                let backend = twr_v2::Backend::parse(&opts.backend).unwrap_or_default();
                let (routed, _) = twr_v2::route("post", backend);
                if routed == twr_v2::Backend::ApiV2 {
                    if !image.is_empty() || alt_text.is_some() || card_uri.is_some() {
                        data = serde_json::json!({"error": "api-v2 post does not support --image/--alt-text/--card-uri (video only supports --video/--file/--alt-text); use --backend cookie"});
                        exit_code = 2;
                    } else {
                        let (d, code) = run_post_write_v2(
                            &opts,
                            &config,
                            text,
                            reply_to,
                            None,
                            None,
                            idempotency_key,
                        )
                        .await;
                        data = d;
                        exit_code = code;
                    }
                } else {
                    let (d, code) = run_post_write(
                        &opts,
                        &config,
                        WriteArgs {
                            operation: "post",
                            text,
                            reply_to,
                            quote_id: None,
                            images: image,
                            video: None,
                            card_uri,
                            edit_target: None,
                            idempotency_key,
                        },
                    )
                    .await;
                    data = d;
                    exit_code = code;
                }
            }
        }
        Command::Reply {
            id,
            text,
            image,
            card_uri,
            idempotency_key,
        } => {
            kind = "write_result";
            let (d, code) = run_post_write(
                &opts,
                &config,
                WriteArgs {
                    operation: "reply",
                    text,
                    reply_to: Some(id),
                    quote_id: None,
                    images: image,
                    video: None,
                    card_uri,
                    edit_target: None,
                    idempotency_key,
                },
            )
            .await;
            data = d;
            exit_code = code;
        }
        Command::Edit {
            id,
            text,
            idempotency_key,
        } => {
            kind = "write_result";
            let (d, code) = run_post_write(
                &opts,
                &config,
                WriteArgs {
                    operation: "edit",
                    text,
                    reply_to: None,
                    quote_id: None,
                    images: vec![],
                    video: None,
                    card_uri: None,
                    edit_target: Some(id),
                    idempotency_key,
                },
            )
            .await;
            data = d;
            exit_code = code;
        }
        Command::DmList { cursor } => {
            kind = "dm_list";
            let (d, code) = run_dm_list(&opts, cursor).await;
            data = d;
            exit_code = code;
        }
        Command::DmRead {
            conversation_id,
            cursor,
        } => {
            kind = "dm_message_list";
            let (d, code) = run_dm_read(&opts, conversation_id, cursor).await;
            data = d;
            exit_code = code;
        }
        Command::DmSend {
            user_id,
            text,
            idempotency_key,
        } => {
            kind = "write_result";
            let (d, code) = run_dm_send(&opts, user_id, text, idempotency_key).await;
            data = d;
            exit_code = code;
        }
        Command::Impressions {
            input,
            idempotency_key,
        } => {
            kind = "write_result";
            let (d, code) = run_impressions(&opts, input, idempotency_key).await;
            data = d;
            exit_code = code;
        }
        Command::Delete {
            id,
            idempotency_key,
        } => {
            kind = "write_result";
            // Delete preview: resolve text prefix best-effort (offline-safe: id only).
            let (d, code) = run_engage(&opts, &config, "delete", id, idempotency_key, None).await;
            data = d;
            exit_code = code;
        }
        Command::Like {
            id,
            idempotency_key,
        } => {
            kind = "write_result";
            let (d, code) = run_engage(&opts, &config, "like", id, idempotency_key, None).await;
            data = d;
            exit_code = code;
        }
        Command::Unlike {
            id,
            idempotency_key,
        } => {
            kind = "write_result";
            let (d, code) = run_engage(&opts, &config, "unlike", id, idempotency_key, None).await;
            data = d;
            exit_code = code;
        }
        Command::Retweet {
            id,
            idempotency_key,
        } => {
            kind = "write_result";
            let (d, code) = run_engage(&opts, &config, "retweet", id, idempotency_key, None).await;
            data = d;
            exit_code = code;
        }
        Command::Unretweet {
            id,
            idempotency_key,
        } => {
            kind = "write_result";
            let (d, code) =
                run_engage(&opts, &config, "unretweet", id, idempotency_key, None).await;
            data = d;
            exit_code = code;
        }
        Command::Bookmark {
            id,
            idempotency_key,
        } => {
            kind = "write_result";
            let (d, code) = run_engage(&opts, &config, "bookmark", id, idempotency_key, None).await;
            data = d;
            exit_code = code;
        }
        Command::Unbookmark {
            id,
            idempotency_key,
        } => {
            kind = "write_result";
            let (d, code) =
                run_engage(&opts, &config, "unbookmark", id, idempotency_key, None).await;
            data = d;
            exit_code = code;
        }
        Command::Follow {
            id,
            idempotency_key,
        } => {
            kind = "write_result";
            let (d, code) = run_engage(&opts, &config, "follow", id, idempotency_key, None).await;
            data = d;
            exit_code = code;
        }
        Command::Unfollow {
            id,
            idempotency_key,
        } => {
            kind = "write_result";
            let (d, code) = run_engage(&opts, &config, "unfollow", id, idempotency_key, None).await;
            data = d;
            exit_code = code;
        }
        Command::Mute {
            id,
            idempotency_key,
        } => {
            kind = "write_result";
            let (d, code) = run_engage(&opts, &config, "mute", id, idempotency_key, None).await;
            data = d;
            exit_code = code;
        }
        Command::Unmute {
            id,
            idempotency_key,
        } => {
            kind = "write_result";
            let (d, code) = run_engage(&opts, &config, "unmute", id, idempotency_key, None).await;
            data = d;
            exit_code = code;
        }
        Command::Block {
            id,
            idempotency_key,
        } => {
            kind = "write_result";
            let (d, code) = run_engage(&opts, &config, "block", id, idempotency_key, None).await;
            data = d;
            exit_code = code;
        }
        Command::Unblock {
            id,
            idempotency_key,
        } => {
            kind = "write_result";
            let (d, code) = run_engage(&opts, &config, "unblock", id, idempotency_key, None).await;
            data = d;
            exit_code = code;
        }
        Command::Pin {
            id,
            idempotency_key,
        } => {
            kind = "write_result";
            let (d, code) = run_engage(&opts, &config, "pin", id, idempotency_key, None).await;
            data = d;
            exit_code = code;
        }
        Command::Unpin {
            id,
            idempotency_key,
        } => {
            kind = "write_result";
            let (d, code) = run_engage(&opts, &config, "unpin", id, idempotency_key, None).await;
            data = d;
            exit_code = code;
        }
        Command::ListCreate {
            name,
            description,
            private,
            idempotency_key,
        } => {
            kind = "write_result";
            let (d, code) = run_list_write(
                &opts,
                &config,
                ListWriteArgs::Create {
                    name,
                    description,
                    private,
                    idempotency_key,
                },
            )
            .await;
            data = d;
            exit_code = code;
        }
        Command::ListEdit {
            id,
            name,
            description,
            private,
            idempotency_key,
        } => {
            kind = "write_result";
            let (d, code) = run_list_write(
                &opts,
                &config,
                ListWriteArgs::Edit {
                    id,
                    name,
                    description,
                    private,
                    idempotency_key,
                },
            )
            .await;
            data = d;
            exit_code = code;
        }
        Command::ListDelete {
            id,
            idempotency_key,
        } => {
            kind = "write_result";
            let (d, code) = run_list_write(
                &opts,
                &config,
                ListWriteArgs::Delete {
                    id,
                    idempotency_key,
                },
            )
            .await;
            data = d;
            exit_code = code;
        }
        Command::ListAddMember {
            list_id,
            user_id,
            idempotency_key,
        } => {
            kind = "write_result";
            let (d, code) = run_list_write(
                &opts,
                &config,
                ListWriteArgs::AddMember {
                    list_id,
                    user_id,
                    idempotency_key,
                },
            )
            .await;
            data = d;
            exit_code = code;
        }
        Command::ListRemoveMember {
            list_id,
            user_id,
            idempotency_key,
        } => {
            kind = "write_result";
            let (d, code) = run_list_write(
                &opts,
                &config,
                ListWriteArgs::RemoveMember {
                    list_id,
                    user_id,
                    idempotency_key,
                },
            )
            .await;
            data = d;
            exit_code = code;
        }
        Command::ListFollow {
            id,
            idempotency_key,
        } => {
            kind = "write_result";
            let (d, code) = run_list_write(
                &opts,
                &config,
                ListWriteArgs::Follow {
                    id,
                    idempotency_key,
                },
            )
            .await;
            data = d;
            exit_code = code;
        }
        Command::ListUnfollow {
            id,
            idempotency_key,
        } => {
            kind = "write_result";
            let (d, code) = run_list_write(
                &opts,
                &config,
                ListWriteArgs::Unfollow {
                    id,
                    idempotency_key,
                },
            )
            .await;
            data = d;
            exit_code = code;
        }
        Command::ListPin {
            id,
            idempotency_key,
        } => {
            kind = "write_result";
            let (d, code) = run_list_write(
                &opts,
                &config,
                ListWriteArgs::Pin {
                    id,
                    idempotency_key,
                },
            )
            .await;
            data = d;
            exit_code = code;
        }
        Command::ListUnpin {
            id,
            idempotency_key,
        } => {
            kind = "write_result";
            let (d, code) = run_list_write(
                &opts,
                &config,
                ListWriteArgs::Unpin {
                    id,
                    idempotency_key,
                },
            )
            .await;
            data = d;
            exit_code = code;
        }
        Command::Quote {
            id,
            text,
            image,
            card_uri,
            idempotency_key,
        } => {
            kind = "write_result";
            let (d, code) = run_post_write(
                &opts,
                &config,
                WriteArgs {
                    operation: "quote",
                    text,
                    reply_to: None,
                    quote_id: Some(id),
                    images: image,
                    video: None,
                    card_uri,
                    edit_target: None,
                    idempotency_key,
                },
            )
            .await;
            data = d;
            exit_code = code;
        }
        Command::Future {
            delay_secs,
            command,
            args,
        } => {
            // `future` delegates: after the delay it runs the inner read
            // for real and returns THAT command's envelope (bead mew — the
            // old stub slept then reported `scheduled:true` without ever
            // executing). `kind` is therefore the inner command's type.
            let (k, d, code) = run_future(&opts, &config, delay_secs, command, args).await;
            kind = k;
            data = d;
            exit_code = code;
        }
        Command::Feed {
            tab,
            max,
            cursor,
            filter,
        } => {
            kind = "tweet_list";
            let (d, code) = run_feed(&opts, &config, tab, max, cursor, filter).await;
            data = d;
            exit_code = code;
        }
        Command::Bookmarks {
            max,
            filter,
            folders,
            folder,
            since,
        } => {
            if folders && folder.is_some() {
                kind = "error";
                let (d, code) = (
                    serde_json::json!({"error": "--folders and --folder are mutually exclusive"}),
                    2,
                );
                data = d;
                exit_code = code;
            } else if folders {
                kind = "bookmark_folder_list";
                let (d, code) = run_bookmark_folders(&opts).await;
                data = d;
                exit_code = code;
            } else if let Some(folder_id) = folder {
                kind = "tweet_list";
                let (d, code) =
                    run_bookmark_folder_timeline(&opts, &config, folder_id, max, since, filter)
                        .await;
                data = d;
                exit_code = code;
            } else {
                kind = "tweet_list";
                let (d, code) = run_bookmarks(&opts, &config, max, filter).await;
                data = d;
                exit_code = code;
            }
        }
        Command::Search {
            query,
            tab,
            max,
            from,
            to,
            lang,
            since,
            until,
            has,
            exclude,
            min_likes,
            min_retweets,
            cursor,
            filter,
            scope,
        } => {
            kind = "tweet_list";
            let q = cli::search::SearchQuery {
                query,
                product: cli::search::SearchProduct::parse(&tab).unwrap_or_default(),
                from,
                to,
                lang,
                since,
                until,
                has,
                exclude,
                min_likes,
                min_retweets,
            };
            let backend = twr_v2::Backend::parse(&opts.backend).unwrap_or_default();
            let (d, code) =
                run_search_v2aware(&opts, &config, q, max, cursor, filter, &scope, backend).await;
            data = d;
            exit_code = code;
        }
        Command::Tweet {
            id,
            reply_scope,
            conversation,
            cursor,
        } => {
            kind = "tweet_detail";
            let (d, code) =
                run_tweet_v2aware(&opts, &config, id, reply_scope, conversation, cursor).await;
            data = d;
            exit_code = code;
        }
        Command::Show { index } => {
            kind = "tweet_detail";
            let (d, code) = run_show(&opts, index);
            data = d;
            exit_code = code;
        }
        Command::Article {
            id,
            markdown,
            output,
        } => {
            kind = "article";
            let (d, code) = run_article(&opts, &config, id, markdown, output).await;
            data = d;
            exit_code = code;
        }
        Command::List { id, max, filter } => {
            kind = "tweet_list";
            let (d, code) = run_list(&opts, &config, id, max, filter).await;
            data = d;
            exit_code = code;
        }
        Command::Lists { id, member_of, max } => {
            kind = "list_list";
            let (d, code) = run_lists(&opts, id, member_of, max).await;
            data = d;
            exit_code = code;
        }
        Command::ListMembers { id, max } => {
            kind = "user_list";
            let (d, code) = run_list_members(&opts, &config, id, max).await;
            data = d;
            exit_code = code;
        }
        Command::Mentions { max, cursor } => {
            kind = "notification_list";
            let (d, code) = run_notifications(&opts, "mentions", max, cursor).await;
            data = d;
            exit_code = code;
        }
        Command::Notifications { max, cursor } => {
            kind = "notification_list";
            let (d, code) = run_notifications(&opts, "all", max, cursor).await;
            data = d;
            exit_code = code;
        }
        Command::User { handle } => {
            kind = "user";
            let (d, code) = run_user(&opts, &config, handle).await;
            data = d;
            exit_code = code;
        }
        Command::UserPosts {
            handle,
            max,
            filter,
        } => {
            kind = "tweet_list";
            let (d, code) = run_user_posts(&opts, &config, handle, max, filter).await;
            data = d;
            exit_code = code;
        }
        Command::UserReplies {
            handle,
            max,
            filter,
        } => {
            kind = "tweet_list";
            let (d, code) =
                run_user_tab(&opts, &config, handle, "UserRepliesTimeline", max, filter).await;
            data = d;
            exit_code = code;
        }
        Command::UserMedia {
            handle,
            max,
            filter,
        } => {
            kind = "tweet_list";
            let (d, code) = run_user_tab(&opts, &config, handle, "UserMedia", max, filter).await;
            data = d;
            exit_code = code;
        }
        Command::Likes {
            handle,
            max,
            filter,
        } => {
            kind = "tweet_list";
            let (d, code) = run_likes(&opts, &config, handle, max, filter).await;
            data = d;
            exit_code = code;
        }
        Command::Followers {
            id,
            max,
            filter: _filter,
            cursor,
        } => {
            kind = "user_list";
            let (d, code) = run_followers(&opts, &config, id, max, cursor).await;
            data = d;
            exit_code = code;
        }
        Command::Headlines { query, max, filter } => {
            kind = "headline_list";
            let (d, code) = run_headlines(&opts, &config, query, max, filter).await;
            data = d;
            exit_code = code;
        }
        Command::Following {
            id,
            max,
            filter: _filter,
            cursor,
        } => {
            kind = "user_list";
            let (d, code) = run_following(&opts, &config, id, max, cursor).await;
            data = d;
            exit_code = code;
        }
    }
    let _ = config;

    // --compact/--fields project SUCCESS data only. Applying them to a
    // non-zero-exit payload would strip the handler's error/outcome keys
    // before handler_error rebuilds the envelope — losing the message and,
    // worse, downgrading outcome:"unknown" so retryable could flip true.
    if exit_code == 0 {
        if opts.compact {
            data = twr_core::apply_compact(data);
        }
        if !opts.fields.is_empty() {
            data = twr_core::apply_fields(&data, &opts.fields);
        }
    }

    // Human view: no explicit machine flag AND a real TTY → render the
    // table. Piped stdout with no flag resolves to YAML above (bead gtg —
    // the auto-YAML-when-piped contract was dead because this branch
    // swallowed every flagless invocation). Failures NEVER take this path
    // (bead 0p9): a non-zero exit must emit the ok:false envelope, not a
    // bare pretty-printed {"error": ...} data blob.
    if exit_code == 0 && stdout_is_tty && !cli.json && !cli.yaml && !cli.toon {
        let text = render_human(kind, &data, &opts);
        println!("{text}");
        return Ok(());
    }

    let mut meta = Meta::new(opts.trace_id.clone());
    meta.command = Some(kind.to_string());

    // CONTRACT FIX (was a systemic bug across ~30 call sites): every command
    // handler above returns an ad-hoc `(serde_json::Value, i32)` tuple, and
    // this used to *always* wrap the result in `Envelope::ok(...)` — which
    // serializes `"ok":true` — even when `exit_code != 0`. Per plan §5.1, an
    // agent must be able to trust `ok`/exit-code together; `ok:true` on a
    // failure silently breaks that. Route any non-zero exit through a real
    // `Envelope::err` instead, reconstructing a `TwrError` from the exit code
    // (via `ErrorKind::from_exit_code`) and whatever message the handler put
    // in `data.error` (or `data.saved`/`data.logged_out` failure shapes).
    if exit_code != 0 && !ok_despite_exit {
        let envelope: Envelope<serde_json::Value> =
            Envelope::err(handler_error(exit_code, &data)).with_meta(meta);
        match opts.format {
            OutputFormat::Json => emit(&envelope),
            OutputFormat::Yaml => emit_yaml(&envelope)?,
            OutputFormat::Toon => twr_core::emit_toon(&envelope),
        }
        std::process::exit(exit_code);
    }

    let envelope = Envelope::ok(kind, data).with_meta(meta);
    match opts.format {
        OutputFormat::Json => emit(&envelope),
        OutputFormat::Yaml => emit_yaml(&envelope)?,
        // TOON renders data only; errors fall back to JSON inside emit_toon.
        OutputFormat::Toon => twr_core::emit_toon(&envelope),
    }
    // ok_despite_exit (status unauthenticated): the ok envelope is the
    // answer; the exit code still carries the auth-required signal.
    if exit_code != 0 {
        std::process::exit(exit_code);
    }
    Ok(())
}

/// The error for a handler's non-zero exit. A handler that explains its own
/// failure (an `error` key, of any value, plus a string `suggestion`)
/// overrides the exit code's generic recovery hint, which can point the wrong
/// way (exit 6 always says to refresh query ids).
fn handler_error(exit_code: i32, data: &serde_json::Value) -> twr_core::TwrError {
    let message = data
        .get("error")
        .and_then(|v| v.as_str())
        .map(str::to_string)
        .unwrap_or_else(|| format!("command failed (exit {exit_code})"));
    let kind =
        twr_core::ErrorKind::from_exit_code(exit_code).unwrap_or(twr_core::ErrorKind::GeneralAuth);
    let mut err = twr_core::TwrError::new(kind, message);
    // Issue #17: handlers annotate write failures with `outcome`
    // ("rejected" | "unknown" | "not_sent"); `state:"unknown"` payloads
    // imply the same. `with_outcome` forces retryable=false on unknown.
    let outcome = data
        .get("outcome")
        .and_then(|v| v.as_str())
        .and_then(twr_core::WriteOutcome::parse)
        .or_else(|| {
            (data.get("state").and_then(|v| v.as_str()) == Some("unknown"))
                .then_some(twr_core::WriteOutcome::Unknown)
        });
    if let Some(outcome) = outcome {
        err = err.with_outcome(outcome);
    }
    match (
        data.get("error"),
        data.get("suggestion").and_then(|s| s.as_str()),
    ) {
        (Some(_), Some(suggestion)) => err.with_suggestion(suggestion),
        _ => err,
    }
}

/// Issue #17: classify an HTTP write failure by status. 404 on the
/// GraphQL endpoint means a stale query id — the mutation never executed
/// (`not_sent`); 5xx after the request was sent is ambiguous (`unknown`);
/// every other status is a definite server refusal (`rejected`).
fn write_http_outcome(status: u16) -> &'static str {
    if status == 404 {
        "not_sent"
    } else if status >= 500 {
        "unknown"
    } else {
        "rejected"
    }
}

/// YAML sibling of `twr_core::emit` — the only other allowed stdout print.
fn emit_yaml<T: serde::Serialize>(envelope: &twr_core::Envelope<T>) -> anyhow::Result<()> {
    let value = serde_json::to_value(envelope)?;
    println!("{}", serde_yaml::to_string(&value)?);
    Ok(())
}

/// Cheap session probe (no browser sweep): true when flags/env/file resolve.
fn has_session() -> bool {
    let env = twr_auth::read_env();
    let file = home_path()
        .map(|h| h.join(".twr").join("session.json"))
        .and_then(|p| twr_auth::load_session(&p));
    twr_auth::resolve(&twr_auth::FlagInput::default(), &env, file, || {
        (twr_auth::SessionCookies::default(), vec![])
    })
    .is_some()
}

/// Tier guard for reads: guest covers UserByScreenName/TweetDetail/UserTweets
/// only; anything else needs session. Returns Some((data, code)) when denied.
fn tier_guard(
    opts: &OutputOptions,
    operation: &str,
    authed: bool,
) -> Option<(serde_json::Value, i32)> {
    let flag = opts
        .tier
        .as_deref()
        .and_then(twr_client::guest::Tier::parse);
    let tier = twr_client::guest::effective_tier(flag, authed);
    if tier == twr_client::guest::Tier::Session {
        return None;
    }
    if tier == twr_client::guest::Tier::Guest && twr_client::guest::guest_covers(operation) {
        return None;
    }
    // Exit 77 (AuthRequired), not 2 (UsagePolicyDenied): the caller has no
    // session-level auth, which is squarely "not logged in" territory per
    // the plan §5.2 exit-code contract, not a usage/policy mistake -- an
    // agent should react to this the same way it reacts to a missing cookie,
    // by running `twr status`/`twr login`, not by second-guessing its flags.
    Some((
        serde_json::json!({"error": format!("tier {} does not cover {operation}; use full session auth", tier.as_str())}),
        77,
    ))
}

fn home_path() -> Option<std::path::PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(std::path::PathBuf::from)
}

/// `twr status`: auth resolution summary (redacted) + config presence.
fn status_data(opts: &OutputOptions) -> serde_json::Value {
    let env = twr_auth::read_env();
    let file = home_path()
        .map(|h| h.join(".twr").join("session.json"))
        .and_then(|p| twr_auth::load_session(&p));
    // Status must not trigger browser extraction (slow, platform-specific):
    // report what the cheap layers resolve.
    let resolved = twr_auth::resolve(&twr_auth::FlagInput::default(), &env, file, || {
        (twr_auth::SessionCookies::default(), vec![])
    });
    match resolved {
        Some(auth) => serde_json::json!({
            "authenticated": true,
            "source": auth.source.name(),
            "browser_requested": env.browser,
            "chrome_profile_requested": env.chrome_profile,
            "trace_id": opts.trace_id,
        }),
        None => serde_json::json!({
            "authenticated": false,
            "source": serde_json::Value::Null,
            "hint": twr_auth::FIRST_RUN_HINT,
            "trace_id": opts.trace_id,
        }),
    }
}

/// Envelope `type` for each top-level subcommand (bead oen). Every clap
/// subcommand MUST appear here — the `catalog_covers_every_clap_subcommand`
/// test enforces it, so `twr commands`/`twr schema` can never silently omit
/// a live command again.
fn envelope_type_of(command: &str) -> &'static str {
    match command {
        "status" => "status",
        "schema" => "schema",
        "commands" => "commands",
        "query-ids" => "query-ids",
        "doctor" => "doctor",
        "login" | "logout" => "auth",
        "cache-search" => "tweet_list",
        "watch" | "watch-add" | "watch-remove" | "watch-list" => "watchlist",
        // completions prints a shell script and mcp serves JSON-RPC stdio —
        // neither emits an envelope; "none" says so explicitly.
        "completions" => "none",
        "update" => "update_result",
        "mcp" => "none",
        "post" | "reply" | "quote" | "edit" | "delete" | "like" | "unlike" | "retweet"
        | "unretweet" | "bookmark" | "unbookmark" | "follow" | "unfollow" | "mute" | "unmute"
        | "block" | "unblock" | "pin" | "unpin" | "list-create" | "list-edit" | "list-delete"
        | "list-add-member" | "list-remove-member" | "list-follow" | "list-unfollow"
        | "list-pin" | "list-unpin" | "dm-send" | "impressions" => "write_result",
        "dm-list" => "dm_list",
        "dm-read" => "dm_message_list",
        "feed" | "bookmarks" | "bookmarks-folders" | "bookmarks-folder" | "search" | "list"
        | "user-posts" | "user-replies" | "user-media" | "likes" => "tweet_list",
        "tweet" | "show" => "tweet_detail",
        "article" => "article",
        "lists" => "list_list",
        "list-members" | "followers" | "following" => "user_list",
        "mentions" | "notifications" => "notification_list",
        "user" => "user",
        "headlines" => "headline_list",
        // `future` delegates: the emitted envelope is the INNER command's
        // type (tweet_list|tweet_detail|user) — see run_future.
        "future" => "delegated",
        _ => "unknown",
    }
}

/// `(name, type, desc)` rows for `twr commands`/`twr schema`, generated
/// from the clap `Command` enum so the catalogs track the real CLI
/// surface (bead oen). Pseudo-entries that clap cannot express as
/// top-level subcommands (flag variants of `bookmarks`, the `watch`
/// sub-ops) are appended explicitly.
fn catalog_entries() -> Vec<(String, &'static str, String)> {
    let mut out: Vec<(String, &'static str, String)> = Vec::new();
    for sub in Cli::command().get_subcommands() {
        let name = sub.get_name().to_string();
        let ty = envelope_type_of(&name);
        let desc = sub.get_about().map(|s| s.to_string()).unwrap_or_default();
        out.push((name, ty, desc));
    }
    // `watch` is one clap subcommand with nested ops — list each op so an
    // agent can discover them (the bare `watch` entry above covers the
    // parent).
    for (suffix, desc) in [
        (
            "add <handle>",
            "Add a handle to the watchlist (gated write)",
        ),
        ("remove <handle>", "Remove a handle (gated write)"),
        ("list", "List watched handles (free read)"),
    ] {
        out.push((format!("watch {suffix}"), "watchlist", desc.to_string()));
    }
    // `bookmarks` flag variants are distinct envelope types.
    out.push((
        "bookmarks --folders".to_string(),
        "bookmark_folder_list",
        "List bookmark folders".to_string(),
    ));
    out.push((
        "bookmarks --folder".to_string(),
        "tweet_list",
        "Tweets in one bookmark folder: bookmarks --folder <id> [--since YYYY-MM-DD]".to_string(),
    ));
    out
}

/// Field-level schemas for each envelope `type` (bead 0p9 — `twr schema`
/// used to print only name→type pairs despite promising "the envelope
/// schema"). Values are JSON-Schema-flavored descriptors; `?` marks
/// optional fields, `[]` an array, `(cmd)` notes command-specific extras.
fn schema_type_fields() -> serde_json::Value {
    let tweet = "Tweet (see SCHEMA.md §Tweet/UserProfile)";
    let page = "{returned:int, truncated?:bool, nextCursor?:string, hasMore?:bool, maxRequested?:int, filterApplied?:bool}";
    serde_json::json!({
        "tweet_list": {
            "tweets": format!("{tweet}[]"),
            "page": page,
            "query": "string? (cache-search echoes the FTS query)"
        },
        "tweet_detail": {
            "note": "data is the Tweet object itself; `tweet --conversation` instead returns {tweets: Tweet[], page: {nextCursor?, hasMore}}"
        },
        "article": {"title": "string", "markdown": "string"},
        "user": "UserProfile (see SCHEMA.md §Tweet/UserProfile)",
        "user_list": {"users": "UserProfile[]", "page": page},
        "list_list": {"lists": "TwitterList[]", "page": page},
        "notification_list": {
            "events": "NotificationEvent[]",
            "tweets": format!("{tweet}[]"),
            "page": page
        },
        "headline_list": {"headlines": format!("{tweet}[]"), "query": "string", "fallback": "string"},
        "bookmark_folder_list": {"folders": "[{id,name}]", "page": "{returned:int}"},
        "watchlist": {"watchlist?": "string[]", "watched?": "bool", "unwatched?": "bool", "handle?": "string", "dry_run?": "bool"},
        "write_result": {"id?": "string", "ok?": "bool", "operation?": "string", "dry_run?": "bool", "graphql_operation?": "CreateTweet|CreateNoteTweet", "idempotent_replay?": "bool", "error?": "string"},
        "dm_list": {"conversations": "DmConversation[]", "page": page},
        "dm_message_list": {"conversation_id": "string", "messages": "DmMessage[]", "page": page},
        "status": {"authenticated": "bool", "source": "flags|env|file|browser|null", "hint?": "string", "browser_requested?": "bool", "chrome_profile_requested?": "bool", "trace_id": "string"},
        "auth": {"saved?": "bool", "logged_out?": "bool", "guide?": "string", "api_v2?": "bool"},
        "doctor": {"checks": "[{check:AUTH|CONFIG|QUERY_ID|TX_ID|TLS|CACHE, status:pass|warn|fail, suggestion?, detail?}]", "refresh_requested": "bool"},
        "query-ids": {"operations": "[{operation, query_id, source?}]"},
        "schema": "this document",
        "commands": "[{name, type, desc}] inventory",
        "update_result": {"updated?": "bool", "check?": "bool", "installed": "string", "latest": "string", "update_available?": "bool", "asset?": "string", "path?": "string", "staged?": "string", "manual_step?": "string", "reason?": "string", "path_shadow?": "{shadowing: string}"},
        "error": {"code": "ErrorKind", "message": "string", "suggestion?": "string", "retryable": "bool", "retry_after_ms?": "int", "failing_input?": "{flag,value}", "outcome?": "rejected|unknown|not_sent"}
    })
}

/// `twr schema`: envelope types per command.
fn schema_data() -> serde_json::Value {
    let commands: Vec<serde_json::Value> = catalog_entries()
        .iter()
        .map(|(name, ty, _)| serde_json::json!({"name": name, "type": ty}))
        .collect();
    serde_json::json!({
        "schema_version": "1",
        "commands": commands,
        "types": schema_type_fields(),
    })
}

/// `twr commands`: machine-readable command inventory.
fn commands_data() -> serde_json::Value {
    serde_json::Value::Array(
        catalog_entries()
            .iter()
            .map(|(name, ty, desc)| serde_json::json!({"name": name, "type": ty, "desc": desc}))
            .collect(),
    )
}

/// `twr query-ids`: resolved ID + source layer per known op.
fn query_ids_data() -> serde_json::Value {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let cache_path = twr_graphql::cache::default_cache_path();
    let disk: twr_graphql::cache::QueryIdCache = cache_path
        .as_deref()
        .and_then(twr_graphql::cache::load)
        .unwrap_or_default();
    let endpoints = load_endpoints();
    let ops: Vec<serde_json::Value> = twr_graphql::FALLBACK_QUERY_IDS
        .iter()
        .map(|(op, _)| {
            let resolved =
                twr_graphql::resolve(op, |name| std::env::var(name).ok(), &disk, &endpoints, now);
            match resolved {
                Some(r) => serde_json::json!({
                    "operation": op,
                    "query_id": r.query_id,
                    "source": format!("{:?}", r.source),
                }),
                None => serde_json::json!({"operation": op, "query_id": null}),
            }
        })
        .collect();
    serde_json::json!({"operations": ops})
}

/// `twr doctor`: independent checks, each {check, status, suggestion}.
fn doctor_data(refresh: bool, opts: &OutputOptions) -> (serde_json::Value, i32) {
    let mut checks: Vec<serde_json::Value> = vec![];
    let mut worst = 0;

    // AUTH: cheap layers only (no browser sweep here).
    let env = twr_auth::read_env();
    let file = home_path()
        .map(|h| h.join(".twr").join("session.json"))
        .and_then(|p| twr_auth::load_session(&p));
    let auth_ok = twr_auth::resolve(&twr_auth::FlagInput::default(), &env, file, || {
        (twr_auth::SessionCookies::default(), vec![])
    })
    .is_some();
    checks.push(serde_json::json!({
        "check": "AUTH",
        "status": if auth_ok { "pass" } else { "fail" },
        "suggestion": if auth_ok { serde_json::Value::Null } else { serde_json::Value::String("run `twr login --guide`, then `twr status`".into()) },
    }));
    if !auth_ok {
        worst = worst.max(77);
    }

    // CONFIG: parsable?
    let cwd = std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
    let home = home_path();
    let (_, errors) = twr_config::load(&cwd, home.as_deref());
    checks.push(serde_json::json!({
        "check": "CONFIG",
        "status": if errors.is_empty() { "pass" } else { "warn" },
        "suggestion": if errors.is_empty() { serde_json::Value::Null } else { serde_json::Value::String(format!("{errors:?}")) },
    }));

    // QUERY_ID: baseline present for every known op?
    let missing: Vec<&&str> = twr_graphql::FALLBACK_QUERY_IDS
        .iter()
        .filter(|(op, _)| twr_graphql::fallback_query_id(op).is_none())
        .map(|(op, _)| op)
        .collect();
    checks.push(serde_json::json!({
        "check": "QUERY_ID",
        "status": if missing.is_empty() { "pass" } else { "fail" },
        "detail": "env pin → 24h disk cache → endpoints.yaml → baseline; EXTRA ids rotate only after a 404",
        "suggestion": if missing.is_empty() { serde_json::Value::Null } else { serde_json::Value::String("run `twr doctor --refresh` once, then retry once".into()) },
    }));
    if !missing.is_empty() {
        worst = worst.max(6);
    }

    // TX_ID: ingredients cached + fresh?
    let tx_path = home_path().map(|h| h.join(".twr").join("transaction_cache.json"));
    let tx_fresh = tx_path.as_deref().map(|p| {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        twr_tx::cache::load_fresh(p, now).is_some()
    });
    checks.push(serde_json::json!({
        "check": "TX_ID",
        "status": match tx_fresh { Some(true) => "pass", _ => "warn" },
        "suggestion": match tx_fresh { Some(true) => serde_json::Value::Null, _ => serde_json::Value::String("transaction ingredients not cached yet — first gated-op call derives them".into()) },
    }));

    // TLS: transport builds offline?
    checks.push(serde_json::json!({
        "check": "TLS",
        "status": "pass",
        "detail": "wreq Chrome-impersonation client constructs (live fingerprint probe is manual: cargo test -p twr-client -- --ignored)",
    }));

    // CACHE: sqlite reachable + counts (independent check, never conflated).
    match twr_cache::default_db_path() {
        None => checks.push(serde_json::json!({
            "check": "CACHE",
            "status": "warn",
            "suggestion": "no home dir — cache unavailable",
        })),
        Some(path) => match twr_cache::open(&path).and_then(|c| twr_cache::health(&c)) {
            Ok(h) => checks.push(serde_json::json!({
                "check": "CACHE",
                "status": "pass",
                "detail": format!("tweets={} media={} watch={} wal={}", h.tweet_count, h.media_count, h.watch_count, h.wal_mode),
            })),
            Err(e) => checks.push(serde_json::json!({
                "check": "CACHE",
                "status": "fail",
                "suggestion": format!("cache db failed: {e}"),
            })),
        },
    }

    let _ = opts;
    (
        serde_json::json!({"checks": checks, "refresh_requested": refresh}),
        worst,
    )
}

/// `twr login`: guide, cookie paste, or browser sweep.
fn login_data(cookie: Option<String>, guide: bool) -> (serde_json::Value, i32) {
    if guide {
        return (serde_json::json!({"guide": twr_auth::LOGIN_GUIDE}), 0);
    }
    if let Some(paste) = cookie {
        let session = twr_auth::session_from_cookie_string(&paste);
        if !session.is_complete() {
            return (
                serde_json::json!({"saved": false, "error": "cookie string lacks auth_token or ct0"}),
                2,
            );
        }
        let path = match home_path().map(|h| h.join(".twr").join("session.json")) {
            Some(p) => p,
            None => {
                return (
                    serde_json::json!({"saved": false, "error": "no home dir"}),
                    1,
                );
            }
        };
        match twr_auth::save_session(&path, &session, false) {
            Ok(twr_auth::SaveOutcome::Saved) => (
                serde_json::json!({"saved": true, "source": "cookie-string"}),
                0,
            ),
            Ok(twr_auth::SaveOutcome::AlreadyValid) => (
                serde_json::json!({"saved": false, "error": "a valid session exists — `twr logout` first"}),
                2,
            ),
            Err(e) => (
                serde_json::json!({"saved": false, "error": e.to_string()}),
                1,
            ),
        }
    } else {
        // Browser sweep (rookie). Redacted summary only.
        let (session, summary) = twr_auth::extract_session_cookies();
        if !session.is_complete() {
            return (
                serde_json::json!({
                    "saved": false,
                    "found": false,
                    "attempts": summary.attempts.iter().map(|a| serde_json::json!({
                        "browser": a.browser.name(),
                        "auth_token_present": a.auth_token_present,
                        "ct0_present": a.ct0_present,
                        "error": a.error,
                    })).collect::<Vec<_>>(),
                    "suggestion": "browser extraction found nothing — use `twr login --cookie '<paste>'` or set TWITTER_AUTH_TOKEN/TWITTER_CT0",
                }),
                77,
            );
        }
        let path = match home_path().map(|h| h.join(".twr").join("session.json")) {
            Some(p) => p,
            None => {
                return (
                    serde_json::json!({"saved": false, "error": "no home dir"}),
                    1,
                );
            }
        };
        match twr_auth::save_session(&path, &session, false) {
            Ok(twr_auth::SaveOutcome::Saved) => (
                serde_json::json!({"saved": true, "source": summary.source}),
                0,
            ),
            Ok(twr_auth::SaveOutcome::AlreadyValid) => (
                serde_json::json!({"saved": false, "error": "a valid session exists — `twr logout` first"}),
                2,
            ),
            Err(e) => (
                serde_json::json!({"saved": false, "error": e.to_string()}),
                1,
            ),
        }
    }
}

fn logout_data() -> (serde_json::Value, i32) {
    match home_path().map(|h| h.join(".twr").join("session.json")) {
        Some(p) => match twr_auth::clear_session(&p) {
            Ok(()) => (serde_json::json!({"logged_out": true}), 0),
            Err(e) => (
                serde_json::json!({"logged_out": false, "error": e.to_string()}),
                1,
            ),
        },
        None => (
            serde_json::json!({"logged_out": false, "error": "no home dir"}),
            1,
        ),
    }
}

// ── read-command runners (plan §1.1 matrix) ──────────────────────────────

enum AuthFail {
    Envelope(twr_core::TwrError),
}

#[allow(clippy::result_large_err)]
fn read_auth(opts: &OutputOptions) -> Result<twr_auth::ResolvedAuth, (AuthFail, i32)> {
    let flags = twr_auth::FlagInput::default();
    let env = twr_auth::read_env();
    let file = home_path()
        .map(|h| h.join(".twr").join("session.json"))
        .and_then(|p| twr_auth::load_session(&p));
    // Cheap layers only — NO browser sweep here (rookie can take minutes;
    // `twr login` (no args) is the explicit sweep entry point). A single
    // re-extraction happens only after a 401/403 from a live call, per the
    // verify policy in twr-auth::verify.
    let resolved = twr_auth::resolve(&flags, &env, file.clone(), || {
        (twr_auth::SessionCookies::default(), vec![])
    });
    // NOTE: single-print-owner — do NOT emit here. The caller emits one
    // Envelope::err and sets exit 77.
    resolved.ok_or_else(|| {
        // No failing_input here (bead 0p9): FlagInput is always default in
        // this path, so attaching "--auth-token: [REDACTED]" reported a
        // flag the user never passed — phantom noise on every auth error.
        let err = twr_core::TwrError::auth_required("no X session — run `twr login --guide`");
        let _ = opts;
        (AuthFail::Envelope(err), 77)
    })
}

fn build_ctx<'a>(
    opts: &OutputOptions,
    config: &twr_config::TwrConfig,
    transport: &'a dyn twr_client::HttpTransport,
    auth: &twr_auth::ResolvedAuth,
) -> cli::exec::ExecCtx<'a> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let disk_cache_path = twr_graphql::cache::default_cache_path();
    let disk = disk_cache_path
        .as_deref()
        .and_then(twr_graphql::cache::load)
        .unwrap_or_default();
    let tx = twr_tx::cache::default_cache_path()
        .and_then(|p| twr_tx::cache::load_fresh(&p, now))
        .and_then(|c| {
            c.key_bytes().ok().map(|kb| cli::exec::TxState {
                inner: twr_tx::ClientTransactionV1::new(kb, c.animation_key),
            })
        });
    let tx_from_cache = tx.is_some();
    let locale = twr_client::headers::locale_tag(|k| std::env::var(k).ok());
    cli::exec::ExecCtx {
        transport,
        creds: twr_client::Credentials {
            auth_token: auth.session.auth_token.clone().unwrap_or_default(),
            ct0: auth.session.ct0.clone().unwrap_or_default(),
            // Forward the FULL cookie string when we have it (Method C /
            // session files that preserved it): a bare auth_token+ct0 pair
            // is exactly what X's code-226 automated-behavior gate rejects
            // on writes. `cookie_header()` prefers this when set.
            cookie_string: auth.session.full_string.clone(),
        },
        throttle: configured_throttle(),
        extra_rotation: twr_graphql::seeded_extra_rotation(),
        disk_cache: disk,
        endpoints: load_endpoints(),
        disk_cache_path,
        now_secs: now,
        max_count: 200,
        request_delay_secs: config.rate_limit.request_delay_secs,
        chrome_major: config
            .browser
            .chrome_major
            .clone()
            .filter(|v| !v.trim().is_empty())
            .unwrap_or_else(|| "133".into()),
        user_agent: config
            .browser
            .user_agent
            .clone()
            .filter(|v| !v.trim().is_empty()),
        locale,
        tx,
        tx_cache_path: twr_tx::cache::default_cache_path(),
        tx_from_cache,
        tx_attempted: false,
        tx_failure: None,
        verbose: opts.verbose > 0,
        diag: std::sync::Arc::new(|line| eprintln!("{line}")),
    }
}

/// Parse `endpoints/endpoints.yaml` (or `./endpoints.yaml`) once — the
/// single source for BOTH the per-op throttle buckets and the `queryId`
/// hand-patch resolution layer (bead hoi: the queryId entries were dead
/// config until wired here).
fn load_endpoints() -> twr_graphql::EndpointsMap {
    for base in [".", "endpoints"] {
        let p = std::path::Path::new(base).join("endpoints.yaml");
        if let Ok(raw) = std::fs::read_to_string(&p) {
            return twr_graphql::load_yaml(Some(&raw));
        }
    }
    twr_graphql::EndpointsMap::new()
}

fn configured_throttle() -> twr_client::Throttle {
    let mut t = twr_client::Throttle::new(twr_client::BucketConfig {
        rps: 1.0,
        burst: 4.0,
    });
    for (op, entry) in load_endpoints() {
        if let (Some(rps), Some(burst)) = (entry.rps, entry.burst) {
            t.set_endpoint(
                &op,
                twr_client::BucketConfig {
                    rps,
                    burst: burst as f64,
                },
            );
        }
    }
    t
}

fn finish_tweets(
    opts: &OutputOptions,
    config: &twr_config::TwrConfig,
    tweets: Vec<twr_model::Tweet>,
    loop_out: twr_client::TimelineResult,
    max: Option<usize>,
    do_filter: bool,
    filter_applied_out: &mut bool,
) -> (serde_json::Value, i32) {
    if let Some(path) = cli::ids::default_last_path() {
        let ids: Vec<String> = tweets.iter().map(|t| t.id.clone()).collect();
        let _ = cli::ids::write_last(&path, &ids);
    }
    let tweets = if do_filter {
        *filter_applied_out = true;
        let cfg = twr_filter::FilterConfig::from_json(&serde_json::json!({
            "mode": config.filter.mode,
            "topN": config.filter.top_n,
            "weights": {
                "likes": config.filter.weights.likes,
                "retweets": config.filter.weights.retweets,
                "replies": config.filter.weights.replies,
                "bookmarks": config.filter.weights.bookmarks,
                "views_log": config.filter.weights.views_log,
            },
        }));
        twr_filter::filter_tweets(tweets, &cfg)
    } else {
        tweets
    };
    let returned = tweets.len();
    let data = serde_json::to_value(&tweets).unwrap_or_default();
    let mut meta_extra = serde_json::json!({
        "returned": returned,
        "truncated": loop_out.truncated,
    });
    if let Some(c) = loop_out.continuation_cursor {
        meta_extra["nextCursor"] = serde_json::json!(c);
        meta_extra["hasMore"] = serde_json::json!(true);
    }
    if let Some(m) = max {
        meta_extra["maxRequested"] = serde_json::json!(m);
    }
    meta_extra["filterApplied"] = serde_json::json!(*filter_applied_out);
    let _ = opts;
    (serde_json::json!({"tweets": data, "page": meta_extra}), 0)
}

async fn run_feed(
    opts: &OutputOptions,
    config: &twr_config::TwrConfig,
    tab: String,
    max: Option<usize>,
    cursor: Option<String>,
    filter: bool,
) -> (serde_json::Value, i32) {
    if let Some(denied) = tier_guard(opts, "HomeTimeline", has_session()) {
        return denied;
    }
    let auth = match read_auth(opts) {
        Ok(a) => a,
        Err((AuthFail::Envelope(err), code)) => {
            return emit_fail(opts, err, code);
        }
    };
    let transport = match twr_client::WreqTransport::new_chrome() {
        Ok(t) => t,
        Err(e) => {
            return (serde_json::json!({"error": format!("transport: {e}")}), 5);
        }
    };
    let mut ctx = build_ctx(opts, config, &transport, &auth);
    let op = if tab == "following" {
        "HomeLatestTimeline"
    } else {
        "HomeTimeline"
    };
    let count = max.unwrap_or(config.fetch.count as usize);
    let vars = serde_json::json!({"includePromotedContent": false, "latestControlAvailable": true, "requestContext": "launch"});
    let out = cli::exec::fetch_tweets_paged(
        &mut ctx,
        op,
        count,
        cursor,
        vars,
        cli::instructions::for_operation(op),
    )
    .await;
    match out {
        Ok((tweets, loop_out)) => {
            let mut fa = false;
            finish_tweets(opts, config, tweets, loop_out, max, filter, &mut fa)
        }
        Err(twr_client::PageError::RateLimited) => {
            (serde_json::json!({"tweets": [], "truncated": true}), 4)
        }
        Err(e) => (
            serde_json::json!({"error": "timeline fetch failed"}),
            page_fetch_exit(&e),
        ),
    }
}

async fn run_bookmarks(
    opts: &OutputOptions,
    config: &twr_config::TwrConfig,
    max: Option<usize>,
    filter: bool,
) -> (serde_json::Value, i32) {
    let auth = match read_auth(opts) {
        Ok(a) => a,
        Err((AuthFail::Envelope(err), code)) => {
            return emit_fail(opts, err, code);
        }
    };
    let transport = match twr_client::WreqTransport::new_chrome() {
        Ok(t) => t,
        Err(e) => return (serde_json::json!({"error": format!("transport: {e}")}), 5),
    };
    let mut ctx = build_ctx(opts, config, &transport, &auth);
    let count = max.unwrap_or(50);
    let vars = serde_json::json!({});
    let out = cli::exec::fetch_tweets_paged(
        &mut ctx,
        "Bookmarks",
        count,
        None,
        vars,
        cli::instructions::for_operation("Bookmarks"),
    )
    .await;
    match out {
        Ok((tweets, loop_out)) => {
            let mut fa = false;
            finish_tweets(opts, config, tweets, loop_out, max, filter, &mut fa)
        }
        Err(twr_client::PageError::RateLimited) => {
            (serde_json::json!({"tweets": [], "truncated": true}), 4)
        }
        Err(e) => (
            serde_json::json!({"error": "bookmarks fetch failed"}),
            page_fetch_exit(&e),
        ),
    }
}

/// `twr bookmarks --folders`: list the account's bookmark folders
/// (`BookmarkFoldersSlice`). Read-only; walks `slice_info.next_cursor`
/// up to 10 pages, mirroring the Python `fetch_bookmark_folders` loop.
async fn run_bookmark_folders(opts: &OutputOptions) -> (serde_json::Value, i32) {
    let auth = match read_auth(opts) {
        Ok(a) => a,
        Err((AuthFail::Envelope(err), code)) => {
            return emit_fail(opts, err, code);
        }
    };
    let transport = match twr_client::WreqTransport::new_chrome() {
        Ok(t) => t,
        Err(e) => return (serde_json::json!({"error": format!("transport: {e}")}), 5),
    };
    let ctx = build_ctx(opts, &twr_config::TwrConfig::default(), &transport, &auth);
    let qid = ctx
        .query_id("BookmarkFoldersSlice")
        .map(|r| r.query_id)
        .unwrap_or_default();
    let headers = twr_client::build_headers(&twr_client::HeaderInput {
        creds: &ctx.creds,
        method: "GET",
        os: twr_client::Os::current(),
        chrome_major: &ctx.chrome_major,
        user_agent: ctx.user_agent.as_deref(),
        locale: &ctx.locale,
        transaction_id: None,
    });
    let refs: Vec<(&str, &str)> = headers
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    let mut folders: Vec<twr_model::BookmarkFolder> = Vec::new();
    let mut cursor: Option<String> = None;
    for _ in 0..10 {
        let mut vars = serde_json::json!({});
        if let Some(c) = &cursor {
            vars["cursor"] = serde_json::json!(c);
        }
        let url = cli::exec::graphql_get_url(&qid, "BookmarkFoldersSlice", &vars, None);
        let resp = match ctx.transport.get(&url, &refs).await {
            Ok(r) => r,
            Err(_) => {
                return (
                    serde_json::json!({"error": "bookmark folders fetch failed"}),
                    5,
                )
            }
        };
        if resp.status == 429 {
            return (serde_json::json!({"error": "rate limited"}), 4);
        }
        if resp.status == 404 {
            return (
                serde_json::json!({"error": "contract drift (stale query ID)"}),
                6,
            );
        }
        // Any other non-2xx is an error, never an empty success (k8h).
        if !(200..300).contains(&resp.status) {
            let kind = twr_core::ErrorKind::from_http_status(resp.status);
            return (
                serde_json::json!({"error": format!("bookmark folders fetch failed: HTTP {}", resp.status)}),
                kind.exit_code(),
            );
        }
        let body: serde_json::Value = serde_json::from_slice(&resp.body).unwrap_or_default();
        let (page, next) = twr_model::parse_bookmark_folders_response(&body);
        folders.extend(page);
        match next {
            Some(n) if Some(&n) != cursor.as_ref() => cursor = Some(n),
            _ => break,
        }
    }
    let data = serde_json::to_value(&folders).unwrap_or_default();
    (
        serde_json::json!({"folders": data, "page": {"returned": folders.len()}}),
        0,
    )
}

/// `twr bookmarks --folder <id> [--since YYYY-MM-DD]`: tweets in one
/// bookmark folder (`BookmarkFolderTimeline`). Same timeline parsing and
/// pagination as the other read commands; `--since` filters client-side by
/// `created_at`, mirroring Python's `_filter_tweets_since`.
async fn run_bookmark_folder_timeline(
    opts: &OutputOptions,
    config: &twr_config::TwrConfig,
    folder_id: String,
    max: Option<usize>,
    since: Option<String>,
    filter: bool,
) -> (serde_json::Value, i32) {
    if folder_id.trim().is_empty() {
        return (
            serde_json::json!({"error": "--folder needs a non-empty folder ID (see `twr bookmarks --folders`)"}),
            2,
        );
    }
    let auth = match read_auth(opts) {
        Ok(a) => a,
        Err((AuthFail::Envelope(err), code)) => {
            return emit_fail(opts, err, code);
        }
    };
    let transport = match twr_client::WreqTransport::new_chrome() {
        Ok(t) => t,
        Err(e) => return (serde_json::json!({"error": format!("transport: {e}")}), 5),
    };
    let mut ctx = build_ctx(opts, config, &transport, &auth);
    let count = max.unwrap_or(50);
    let vars = serde_json::json!({
        "bookmark_collection_id": folder_id,
        "includePromotedContent": false,
    });
    let out = cli::exec::fetch_tweets_paged(
        &mut ctx,
        "BookmarkFolderTimeline",
        count,
        None,
        vars,
        cli::instructions::for_operation("BookmarkFolderTimeline"),
    )
    .await;
    match out {
        Ok((tweets, loop_out)) => {
            let tweets = match since {
                Some(ref cutoff) => filter_tweets_since(tweets, cutoff),
                None => tweets,
            };
            let mut fa = false;
            finish_tweets(opts, config, tweets, loop_out, max, filter, &mut fa)
        }
        Err(twr_client::PageError::RateLimited) => {
            (serde_json::json!({"tweets": [], "truncated": true}), 4)
        }
        Err(e) => (
            serde_json::json!({"error": format!("bookmark folder {folder_id} fetch failed")}),
            page_fetch_exit(&e),
        ),
    }
}

/// Client-side `--since YYYY-MM-DD` filter over `created_at`, mirroring
/// Python's `_filter_tweets_since` (invalid dates are a usage error, exit 2
/// at the call site is the caller's job — here we treat strictly: a tweet
/// that cannot be parsed as a date is dropped, same as the Python `except`).
fn filter_tweets_since(tweets: Vec<twr_model::Tweet>, since: &str) -> Vec<twr_model::Tweet> {
    let cutoff = naive_ymd(since);
    let Some((cy, cm, cd)) = cutoff else {
        return tweets;
    };
    tweets
        .into_iter()
        .filter(|t| match tweet_ymd(&t.created_at) {
            Some((y, m, d)) => (y, m, d) >= (cy, cm, cd),
            None => false,
        })
        .collect()
}

/// Parse `YYYY-MM-DD` strictly (no chrono dep in this crate).
fn naive_ymd(s: &str) -> Option<(u32, u32, u32)> {
    let mut it = s.split('-');
    let (y, m, d) = (it.next()?, it.next()?, it.next()?);
    if it.next().is_some() {
        return None;
    }
    let (y, m, d) = (y.parse().ok()?, m.parse().ok()?, d.parse().ok()?);
    ((1..=12).contains(&m) && (1..=31).contains(&d)).then_some((y, m, d))
}

/// Parse X's `created_at` (`Mon Jan 01 00:00:00 +0000 2024`) down to a
/// comparable `(y, m, d)`. Returns None when the shape is unexpected.
fn tweet_ymd(created_at: &str) -> Option<(u32, u32, u32)> {
    let parts: Vec<&str> = created_at.split_whitespace().collect();
    if parts.len() < 6 {
        return None;
    }
    let month = match parts[1] {
        "Jan" => 1,
        "Feb" => 2,
        "Mar" => 3,
        "Apr" => 4,
        "May" => 5,
        "Jun" => 6,
        "Jul" => 7,
        "Aug" => 8,
        "Sep" => 9,
        "Oct" => 10,
        "Nov" => 11,
        "Dec" => 12,
        _ => return None,
    };
    let day: u32 = parts[2].parse().ok()?;
    let year: u32 = parts[5].parse().ok()?;
    Some((year, month, day))
}

async fn run_search(
    opts: &OutputOptions,
    config: &twr_config::TwrConfig,
    q: cli::search::SearchQuery,
    max: Option<usize>,
    cursor: Option<String>,
    filter: bool,
) -> (serde_json::Value, i32) {
    // Guest tier never covers search: deny before auth so --tier guest gets exit 2, not 77.
    if let Some(denied) = tier_guard(opts, "SearchTimeline", has_session()) {
        return denied;
    }
    let auth = match read_auth(opts) {
        Ok(a) => a,
        Err((AuthFail::Envelope(err), code)) => {
            return emit_fail(opts, err, code);
        }
    };
    let transport = match twr_client::WreqTransport::new_chrome() {
        Ok(t) => t,
        Err(e) => return (serde_json::json!({"error": format!("transport: {e}")}), 5),
    };
    let mut ctx = build_ctx(opts, config, &transport, &auth);
    let count = max.unwrap_or(config.fetch.count as usize);
    let vars = serde_json::json!({"rawQuery": q.raw_query(), "product": q.product.as_str()});
    let out = cli::exec::fetch_tweets_paged(
        &mut ctx,
        "SearchTimeline",
        count,
        cursor,
        vars,
        cli::instructions::for_operation("SearchTimeline"),
    )
    .await;
    match out {
        Ok((tweets, loop_out)) => {
            let mut fa = false;
            finish_tweets(opts, config, tweets, loop_out, max, filter, &mut fa)
        }
        Err(twr_client::PageError::RateLimited) => {
            (serde_json::json!({"tweets": [], "truncated": true}), 4)
        }
        Err(e) => (
            serde_json::json!({"error": "search fetch failed"}),
            page_fetch_exit(&e),
        ),
    }
}

async fn run_tweet(
    opts: &OutputOptions,
    config: &twr_config::TwrConfig,
    id: String,
    conversation: bool,
    cursor: Option<String>,
) -> (serde_json::Value, i32) {
    let Some(tweet_id) = cli::ids::normalize_tweet_id(&id) else {
        return (
            serde_json::json!({"error": format!("not a tweet ID or URL: {id}")}),
            2,
        );
    };
    let auth = match read_auth(opts) {
        Ok(a) => a,
        Err((AuthFail::Envelope(err), code)) => {
            return emit_fail(opts, err, code);
        }
    };
    let transport = match twr_client::WreqTransport::new_chrome() {
        Ok(t) => t,
        Err(e) => return (serde_json::json!({"error": format!("transport: {e}")}), 5),
    };
    let mut ctx = build_ctx(opts, config, &transport, &auth);
    // Full variable set mirrors Python fetch_tweet_detail (focal + ranking
    // + community/voice/birdwatch toggles); the detail endpoint rejects
    // sparse variable sets.
    let mut vars = serde_json::json!({
        "focalTweetId": tweet_id,
        "referrer": "tweet",
        "with_rux_injections": false,
        "includePromotedContent": true,
        "rankingMode": "Relevance",
        "withCommunity": true,
        "withQuickPromoteEligibilityTweetFields": true,
        "withBirdwatchNotes": true,
        "withVoice": true,
    });
    if conversation {
        if let Some(c) = &cursor {
            vars["cursor"] = serde_json::json!(c);
        }
    }
    let toggles = serde_json::json!({
        "withArticleRichContentState": true,
        "withArticlePlainText": false,
        "withGrokAnalyze": false,
        "withDisallowedReplyControls": false,
    });
    match cli::exec::fetch_parsed_page_with_toggles(
        &mut ctx,
        "TweetDetail",
        vars,
        cli::instructions::for_operation("TweetDetail"),
        Some(toggles),
    )
    .await
    {
        Ok((tweets, next_cursor)) => {
            if tweets.is_empty() {
                return (
                    serde_json::json!({"error": "tweet not found (tombstone/unavailable)"}),
                    3,
                );
            }
            // --conversation: ship the whole parsed page (ancestors/context +
            // focal + replies) with its cursor so threaded readers need no
            // separate search request.
            if conversation {
                return (
                    serde_json::json!({
                        "tweets": tweets,
                        "page": {
                            "hasMore": next_cursor.is_some(),
                            "nextCursor": next_cursor,
                        },
                    }),
                    0,
                );
            }
            // Focal-first: for a reply tweet's detail page, X returns the
            // ancestor/conversation context BEFORE the focal tweet itself --
            // the focal tweet is the entry whose rest_id matches the
            // requested focalTweetId, not necessarily entries[0] (live-found
            // 2026-09-16: requesting a reply's detail returned its PARENT).
            // Fall back to entries[0] only if no entry matches (preserves
            // the old behavior for shapes where the focal id is absent).
            let t = tweets
                .iter()
                .find(|t| t.id == tweet_id)
                .or(tweets.first())
                .expect("non-empty, checked above")
                .clone();
            (serde_json::to_value(&t).unwrap_or_default(), 0)
        }
        Err(twr_client::PageError::RateLimited) => {
            (serde_json::json!({"error": "rate limited"}), 4)
        }
        Err(e) => (
            serde_json::json!({"error": "tweet fetch failed"}),
            page_fetch_exit(&e),
        ),
    }
}

fn run_show(_opts: &OutputOptions, index: usize) -> (serde_json::Value, i32) {
    let path = match cli::ids::default_last_path() {
        Some(p) => p,
        None => return (serde_json::json!({"error": "no home dir"}), 1),
    };
    match cli::ids::read_last_nth(&path, index) {
        Some(id) => (serde_json::json!({"id": id, "index": index}), 0),
        None => (
            serde_json::json!({"error": format!("show {index} out of range")}),
            3,
        ),
    }
}

async fn run_article(
    opts: &OutputOptions,
    config: &twr_config::TwrConfig,
    id: String,
    markdown: bool,
    output: Option<String>,
) -> (serde_json::Value, i32) {
    let (data, code) = run_tweet(opts, config, id, false, None).await;
    if code != 0 {
        return (data, code);
    }
    // article_title/article_text already carry the Draft.js→Markdown render
    // from twr-model (h1-3/quote/lists/code/links/images). --markdown selects
    // the markdown document shape; --output writes it to a file.
    if !markdown {
        if let Some(path) = output {
            let _ = std::fs::write(
                &path,
                serde_json::to_string_pretty(&data).unwrap_or_default(),
            );
        }
        return (data, code);
    }
    let title = data
        .get("article_title")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let text = data
        .get("article_text")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let doc = if title.is_empty() {
        text.to_string()
    } else {
        format!("# {title}\n\n{text}")
    };
    if let Some(path) = output {
        if std::fs::write(&path, &doc).is_err() {
            return (
                serde_json::json!({"error": format!("cannot write {path}")}),
                7,
            );
        }
    }
    (serde_json::json!({"title": title, "markdown": doc}), 0)
}

async fn run_list(
    opts: &OutputOptions,
    config: &twr_config::TwrConfig,
    id: String,
    max: Option<usize>,
    filter: bool,
) -> (serde_json::Value, i32) {
    let Some(list_id) = cli::ids::normalize_list_id(&id) else {
        return (
            serde_json::json!({"error": format!("not a list ID or URL: {id}")}),
            2,
        );
    };
    let auth = match read_auth(opts) {
        Ok(a) => a,
        Err((AuthFail::Envelope(err), code)) => {
            return emit_fail(opts, err, code);
        }
    };
    let transport = match twr_client::WreqTransport::new_chrome() {
        Ok(t) => t,
        Err(e) => return (serde_json::json!({"error": format!("transport: {e}")}), 5),
    };
    let mut ctx = build_ctx(opts, config, &transport, &auth);
    let count = max.unwrap_or(config.fetch.count as usize);
    let vars = serde_json::json!({"listId": list_id});
    let out = cli::exec::fetch_tweets_paged(
        &mut ctx,
        "ListLatestTweetsTimeline",
        count,
        None,
        vars,
        cli::instructions::for_operation("ListLatestTweetsTimeline"),
    )
    .await;
    match out {
        Ok((tweets, loop_out)) => {
            let mut fa = false;
            finish_tweets(opts, config, tweets, loop_out, max, filter, &mut fa)
        }
        Err(twr_client::PageError::RateLimited) => {
            (serde_json::json!({"tweets": [], "truncated": true}), 4)
        }
        Err(e) => (
            serde_json::json!({"error": "list fetch failed"}),
            page_fetch_exit(&e),
        ),
    }
}

/// Resolve the numeric user id for `Lists` calls: explicit `--id` wins,
/// otherwise the authenticated account — first from the `twid` cookie
/// decoded at login time (offline, always works for Method C sessions),
/// then via the 1.1 `account/settings.json` chain (bird's `getCurrentUser`
/// candidate URLs verbatim). Returns the id or an `(error, exit)` tuple —
/// settings endpoints need session cookies, so guest tier never reaches
/// here (read_auth already gated).
///
/// NOTE (live-verified 2026-09-20): the settings/verify_credentials chain
/// returns 401/403 with cookie auth even on live sessions, so the twid
/// path is the one that actually fires in practice.
async fn resolve_self_user_id(
    ctx: &cli::exec::ExecCtx<'_>,
) -> Result<String, (serde_json::Value, i32)> {
    // Fast path: twid-decoded id from the session's full cookie paste.
    // The full paste rides in the Cookie header (see `cookie_header`), so
    // parse it the same way login did.
    if let Some(twid) = twr_auth::decode_twid_user_id(
        &twr_auth::parse_cookie_string(&ctx.creds.cookie_header())
            .get("twid")
            .cloned()
            .unwrap_or_default(),
    ) {
        return Ok(twid);
    }
    const CANDIDATES: &[&str] = &[
        "https://x.com/i/api/account/settings.json",
        "https://api.twitter.com/1.1/account/settings.json",
        "https://x.com/i/api/account/verify_credentials.json?skip_status=true&include_entities=false",
        "https://api.twitter.com/1.1/account/verify_credentials.json?skip_status=true&include_entities=false",
    ];
    let headers = twr_client::build_headers(&twr_client::HeaderInput {
        creds: &ctx.creds,
        method: "GET",
        os: twr_client::Os::current(),
        chrome_major: &ctx.chrome_major,
        user_agent: ctx.user_agent.as_deref(),
        locale: &ctx.locale,
        transaction_id: None,
    });
    let refs: Vec<(&str, &str)> = headers
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    for url in CANDIDATES {
        let Ok(resp) = ctx.transport.get(url, &refs).await else {
            continue;
        };
        if !(200..300).contains(&resp.status) {
            continue;
        }
        let Ok(body) = serde_json::from_slice::<serde_json::Value>(&resp.body) else {
            continue;
        };
        // settings.json: {screen_name, user_id(_str)}; verify_credentials:
        // nested under `user` in some builds — try both, bird verbatim.
        let id = body
            .get("user_id_str")
            .or_else(|| body.get("user_id"))
            .and_then(|v| {
                v.as_str()
                    .map(str::to_string)
                    .or_else(|| v.as_u64().map(|n| n.to_string()))
            })
            .or_else(|| {
                body.pointer("/user/id_str")
                    .and_then(|v| v.as_str())
                    .map(str::to_string)
            });
        if let Some(id) = id.filter(|s| !s.is_empty()) {
            return Ok(id);
        }
    }
    Err((
        serde_json::json!({"error": "could not determine own user id — pass --id explicitly"}),
        6,
    ))
}

/// `twr lists [--id <user_id>] [--member-of]`: enumerate owned lists
/// (`ListOwnerships`) or memberships (`ListMemberships`). Both take
/// `{userId, count, isListMembershipShown}` and walk
/// `data.user.result.timeline.timeline.instructions` for
/// `content.itemContent.list` entries (bird/xfetch verbatim). Cursor-paged
/// internally until `max` or the cursor stops.
async fn run_lists(
    opts: &OutputOptions,
    id: Option<String>,
    member_of: bool,
    max: Option<usize>,
) -> (serde_json::Value, i32) {
    let auth = match read_auth(opts) {
        Ok(a) => a,
        Err((AuthFail::Envelope(err), code)) => {
            return emit_fail(opts, err, code);
        }
    };
    let transport = match twr_client::WreqTransport::new_chrome() {
        Ok(t) => t,
        Err(e) => return (serde_json::json!({"error": format!("transport: {e}")}), 5),
    };
    let config = twr_config::TwrConfig::default();
    let mut ctx = build_ctx(opts, &config, &transport, &auth);
    let op = if member_of {
        "ListMemberships"
    } else {
        "ListOwnerships"
    };
    let user_id = match id {
        Some(explicit) => explicit,
        None => match resolve_self_user_id(&ctx).await {
            Ok(uid) => uid,
            Err(fail) => return fail,
        },
    };
    let want = max.unwrap_or(100);
    let mut lists: Vec<twr_model::TwitterList> = Vec::new();
    let mut cursor: Option<String> = None;
    let mut truncated = false;
    loop {
        let mut vars = serde_json::json!({
            "userId": user_id,
            "count": 100,
            "isListMembershipShown": true,
            "isListMemberTargetUserId": user_id,
        });
        if let Some(c) = &cursor {
            vars["cursor"] = serde_json::json!(c);
        }
        match cli::exec::fetch_parsed_page_generic(
            &mut ctx,
            op,
            vars,
            cli::instructions::for_operation(op),
            twr_model::parse_lists_response,
        )
        .await
        {
            Ok((page, next)) => {
                let fresh: Vec<_> = page
                    .into_iter()
                    .filter(|l| !lists.iter().any(|seen| seen.id == l.id))
                    .collect();
                let added = fresh.len();
                lists.extend(fresh);
                if lists.len() >= want {
                    lists.truncate(want);
                    cursor = next;
                    break;
                }
                match next {
                    Some(n) if Some(&n) != cursor.as_ref() && added > 0 => cursor = Some(n),
                    _ => {
                        cursor = next.filter(|_| lists.len() < want);
                        break;
                    }
                }
            }
            Err(twr_client::PageError::RateLimited) => {
                truncated = true;
                break;
            }
            Err(e) => {
                return (
                    serde_json::json!({"error": format!("{op} fetch failed")}),
                    page_fetch_exit(&e),
                );
            }
        }
    }
    let returned = lists.len();
    let data = serde_json::to_value(&lists).unwrap_or_default();
    let mut page = serde_json::json!({"returned": returned, "truncated": truncated});
    if let Some(c) = cursor {
        page["nextCursor"] = serde_json::json!(c);
        page["hasMore"] = serde_json::json!(true);
    }
    (serde_json::json!({"lists": data, "page": page}), 0)
}

/// `twr list-members <list_id>`: members of one list (`ListMembers`,
/// `{listId, count, cursor?}` → `data.list.members_timeline.timeline.
/// instructions` with `user_results.result` entries). Members ARE users:
/// the envelope reuses the `user_list` shape from followers/following
/// verbatim (`{"users": [...], "page": {...}}`), parsed via
/// `parse_user_result` — no new model type.
async fn run_list_members(
    opts: &OutputOptions,
    config: &twr_config::TwrConfig,
    id: String,
    max: Option<usize>,
) -> (serde_json::Value, i32) {
    let Some(list_id) = cli::ids::normalize_list_id(&id) else {
        return (
            serde_json::json!({"error": format!("not a list ID or URL: {id}")}),
            2,
        );
    };
    let auth = match read_auth(opts) {
        Ok(a) => a,
        Err((AuthFail::Envelope(err), code)) => {
            return emit_fail(opts, err, code);
        }
    };
    let transport = match twr_client::WreqTransport::new_chrome() {
        Ok(t) => t,
        Err(e) => return (serde_json::json!({"error": format!("transport: {e}")}), 5),
    };
    let mut ctx = build_ctx(opts, config, &transport, &auth);
    let want = max.unwrap_or(config.fetch.count as usize);
    let mut members: Vec<twr_model::UserProfile> = Vec::new();
    let mut cursor: Option<String> = None;
    let mut truncated = false;
    loop {
        let mut vars = serde_json::json!({"listId": list_id, "count": 20});
        if let Some(c) = &cursor {
            vars["cursor"] = serde_json::json!(c);
        }
        match cli::exec::fetch_parsed_page_generic(
            &mut ctx,
            "ListMembers",
            vars,
            cli::instructions::for_operation("ListMembers"),
            twr_model::parse_list_members_response,
        )
        .await
        {
            Ok((page, next)) => {
                let fresh: Vec<_> = page
                    .into_iter()
                    .filter(|m| !members.iter().any(|seen| seen.id == m.id))
                    .collect();
                let added = fresh.len();
                members.extend(fresh);
                if members.len() >= want {
                    members.truncate(want);
                    cursor = next;
                    break;
                }
                match next {
                    Some(n) if Some(&n) != cursor.as_ref() && added > 0 => cursor = Some(n),
                    _ => {
                        cursor = next.filter(|_| members.len() < want);
                        break;
                    }
                }
            }
            Err(twr_client::PageError::RateLimited) => {
                truncated = true;
                break;
            }
            Err(e) => {
                return (
                    serde_json::json!({"error": format!("list {list_id} members fetch failed")}),
                    page_fetch_exit(&e),
                );
            }
        }
    }
    // Same user_list envelope as followers/following (extract_user_list).
    let returned = members.len();
    let mut data = serde_json::json!({
        "users": members,
        "page": {"returned": returned, "maxRequested": max, "truncated": truncated},
    });
    if let Some(c) = cursor {
        data["page"]["nextCursor"] = serde_json::Value::String(c);
        data["page"]["hasMore"] = serde_json::Value::Bool(true);
    }
    (data, 0)
}

/// Shared user-result fetch through an already-built ctx (bead vmn):
/// nested runners (user-posts/likes/user-tab/followers) resolve the handle
/// on the SAME auth+transport+ctx they then page with, instead of `run_user`
/// building a whole second set and round-tripping the profile through JSON.
/// Errors are the same `(envelope, exit)` pairs `run_user` emits.
///
/// Accepts a screen name OR a bare numeric user id (issue #18): ids go
/// through `UserByRestId` (`{"userId": ...}`), names through
/// `UserByScreenName` (`{"screen_name": ...}`) — one rule for every
/// user-target argument.
async fn user_lookup(
    ctx: &mut cli::exec::ExecCtx<'_>,
    arg: &str,
) -> Result<twr_model::UserProfile, (serde_json::Value, i32)> {
    let trimmed = arg.trim();
    let (operation, vars, label) = if let Some(id) = cli::ids::numeric_user_id(trimmed) {
        (
            "UserByRestId",
            serde_json::json!({"userId": id}),
            trimmed.to_string(),
        )
    } else {
        (
            "UserByScreenName",
            serde_json::json!({"screen_name": trimmed.trim_start_matches('@')}),
            format!("@{}", trimmed.trim_start_matches('@')),
        )
    };
    // Both ops return a user result, not a timeline: single GET.
    let qid = ctx
        .query_id(operation)
        .map(|r| r.query_id)
        .unwrap_or_default();
    let url = cli::exec::graphql_get_url(&qid, operation, &vars, None);
    let headers = twr_client::build_headers(&twr_client::HeaderInput {
        creds: &ctx.creds,
        method: "GET",
        os: twr_client::Os::current(),
        chrome_major: &ctx.chrome_major,
        user_agent: ctx.user_agent.as_deref(),
        locale: &ctx.locale,
        transaction_id: None,
    });
    let refs: Vec<(&str, &str)> = headers
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    let resp = match ctx.transport.get(&url, &refs).await {
        Ok(r) => r,
        Err(_) => {
            return Err((serde_json::json!({"error": "user fetch failed"}), 5));
        }
    };
    if resp.status == 429 {
        return Err((serde_json::json!({"error": "rate limited"}), 4));
    }
    if resp.status == 404 {
        return Err((
            serde_json::json!({"error": "contract drift (stale query ID)"}),
            6,
        ));
    }
    // Any other non-2xx is an error, never an empty success (k8h).
    if !(200..300).contains(&resp.status) {
        let kind = twr_core::ErrorKind::from_http_status(resp.status);
        return Err((
            serde_json::json!({"error": format!("user fetch failed: HTTP {}", resp.status)}),
            kind.exit_code(),
        ));
    }
    let body: serde_json::Value = serde_json::from_slice(&resp.body).unwrap_or_default();
    let result = body
        .pointer("/data/user/result")
        .cloned()
        .unwrap_or_default();
    twr_model::parse_user_result(&result).ok_or_else(|| {
        (
            serde_json::json!({"error": format!("user {label} not found")}),
            3,
        )
    })
}

/// Resolve a user-target argument to a numeric id for the timeline
/// commands (issue #18): a bare numeric id needs NO lookup — it already
/// is the `userId` the timeline call wants; a screen name still goes
/// through [`user_lookup`].
async fn user_id_for_timeline(
    ctx: &mut cli::exec::ExecCtx<'_>,
    arg: &str,
) -> Result<String, (serde_json::Value, i32)> {
    if let Some(id) = cli::ids::numeric_user_id(arg.trim()) {
        return Ok(id);
    }
    user_lookup(ctx, arg).await.map(|u| u.id)
}

async fn run_user(
    opts: &OutputOptions,
    config: &twr_config::TwrConfig,
    handle: String,
) -> (serde_json::Value, i32) {
    let auth = match read_auth(opts) {
        Ok(a) => a,
        Err((AuthFail::Envelope(err), code)) => {
            return emit_fail(opts, err, code);
        }
    };
    let transport = match twr_client::WreqTransport::new_chrome() {
        Ok(t) => t,
        Err(e) => return (serde_json::json!({"error": format!("transport: {e}")}), 5),
    };
    let mut ctx = build_ctx(opts, config, &transport, &auth);
    match user_lookup(&mut ctx, &handle).await {
        Ok(u) => (serde_json::to_value(&u).unwrap_or_default(), 0),
        Err((d, c)) => (d, c),
    }
}

async fn run_user_posts(
    opts: &OutputOptions,
    config: &twr_config::TwrConfig,
    handle: String,
    max: Option<usize>,
    filter: bool,
) -> (serde_json::Value, i32) {
    // Resolve handle -> user id AND page on ONE auth+transport+ctx (bead
    // vmn): previously `run_user` built a full second set and the profile
    // round-tripped through JSON only to be re-parsed for its id.
    let auth = match read_auth(opts) {
        Ok(a) => a,
        Err((AuthFail::Envelope(err), code)) => {
            return emit_fail(opts, err, code);
        }
    };
    let transport = match twr_client::WreqTransport::new_chrome() {
        Ok(t) => t,
        Err(e) => return (serde_json::json!({"error": format!("transport: {e}")}), 5),
    };
    let mut ctx = build_ctx(opts, config, &transport, &auth);
    let uid = match user_id_for_timeline(&mut ctx, &handle).await {
        Ok(id) => id,
        Err((d, c)) => return (d, c),
    };
    let count = max.unwrap_or(config.fetch.count as usize);
    // Full variable set mirrors Python fetch_user_tweets/likes; sparse sets parse empty.
    let vars = serde_json::json!({
        "userId": uid,
        "includePromotedContent": true,
        "withQuickPromoteEligibilityTweetFields": true,
        "withVoice": true,
        "withV2Timeline": true,
    });
    let out = cli::exec::fetch_tweets_paged(
        &mut ctx,
        "UserTweets",
        count,
        None,
        vars,
        cli::instructions::for_operation("UserTweets"),
    )
    .await;
    match out {
        Ok((tweets, loop_out)) => {
            let mut fa = false;
            finish_tweets(opts, config, tweets, loop_out, max, filter, &mut fa)
        }
        Err(twr_client::PageError::RateLimited) => {
            (serde_json::json!({"tweets": [], "truncated": true}), 4)
        }
        Err(e) => (
            serde_json::json!({"error": "user-posts fetch failed"}),
            page_fetch_exit(&e),
        ),
    }
}

async fn run_likes(
    opts: &OutputOptions,
    config: &twr_config::TwrConfig,
    handle: String,
    max: Option<usize>,
    filter: bool,
) -> (serde_json::Value, i32) {
    // Own-account-only per X; noted in schema. Same plumbing as user-posts.
    // One auth+transport+ctx for lookup + paging (bead vmn).
    let auth = match read_auth(opts) {
        Ok(a) => a,
        Err((AuthFail::Envelope(err), code)) => {
            return emit_fail(opts, err, code);
        }
    };
    let transport = match twr_client::WreqTransport::new_chrome() {
        Ok(t) => t,
        Err(e) => return (serde_json::json!({"error": format!("transport: {e}")}), 5),
    };
    let mut ctx = build_ctx(opts, config, &transport, &auth);
    let uid = match user_id_for_timeline(&mut ctx, &handle).await {
        Ok(id) => id,
        Err((d, c)) => return (d, c),
    };
    let count = max.unwrap_or(config.fetch.count as usize);
    // Full variable set mirrors Python fetch_user_tweets/likes; sparse sets parse empty.
    let vars = serde_json::json!({
        "userId": uid,
        "includePromotedContent": true,
        "withQuickPromoteEligibilityTweetFields": true,
        "withVoice": true,
        "withV2Timeline": true,
    });
    let out = cli::exec::fetch_tweets_paged(
        &mut ctx,
        "Likes",
        count,
        None,
        vars,
        cli::instructions::for_operation("Likes"),
    )
    .await;
    match out {
        Ok((tweets, loop_out)) => {
            let mut fa = false;
            finish_tweets(opts, config, tweets, loop_out, max, filter, &mut fa)
        }
        Err(twr_client::PageError::RateLimited) => {
            (serde_json::json!({"tweets": [], "truncated": true}), 4)
        }
        Err(e) => (
            serde_json::json!({"error": "likes fetch failed"}),
            page_fetch_exit(&e),
        ),
    }
}

/// `twr mentions` / `twr notifications`: URT notifications REST endpoint
/// (`GET /i/api/2/notifications/{mentions,all}.json`, xfetch's
/// `NotificationsMixin` verbatim including the tx-id header). NOT GraphQL:
/// no query ID, no 4-layer resolver, no instruction extractor — the parser
/// is `parse_notifications_response` (globalObjects + addEntries).
/// `mentions` is the same endpoint with `kind=mentions` (server-side
/// filter), NOT a client-side filter over `all` and NOT UserTweetsAndReplies
/// scoped to self (that returns your own tweets+replies, not others'
/// mentions of you) — disambiguation recorded per bead o1l.1.2.
/// Envelope `notification_list`: `{events: NotificationEvent[],
/// tweets: Tweet[], page: {returned, nextCursor?, hasMore}}`.
async fn run_notifications(
    opts: &OutputOptions,
    kind: &'static str,
    max: Option<usize>,
    cursor: Option<String>,
) -> (serde_json::Value, i32) {
    debug_assert!(kind == "mentions" || kind == "all");
    let auth = match read_auth(opts) {
        Ok(a) => a,
        Err((AuthFail::Envelope(err), code)) => {
            return emit_fail(opts, err, code);
        }
    };
    let transport = match twr_client::WreqTransport::new_chrome() {
        Ok(t) => t,
        Err(e) => return (serde_json::json!({"error": format!("transport: {e}")}), 5),
    };
    let config = twr_config::TwrConfig::default();
    let mut ctx = build_ctx(opts, &config, &transport, &auth);
    // Throttle under the same token bucket as the other reads.
    let wait = ctx.throttle.wait_secs(
        "Notifications",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs_f64())
            .unwrap_or(0.0),
    );
    if wait > 0.0 {
        tokio::time::sleep(std::time::Duration::from_secs_f64(wait)).await;
    }
    let count = max.unwrap_or(20);
    let url = twr_client::notifications_url(kind, count, cursor.as_deref());
    // Same header set as GraphQL, but the notifications Referer path and a
    // freshly minted tx-id (xfetch mints unconditionally per request here —
    // unlike the GraphQL path where the id attaches to GATED_OPS only).
    let mut headers = twr_client::build_headers(&twr_client::HeaderInput {
        creds: &ctx.creds,
        method: "GET",
        os: twr_client::Os::current(),
        chrome_major: &ctx.chrome_major,
        user_agent: ctx.user_agent.as_deref(),
        locale: &ctx.locale,
        transaction_id: ctx
            .tx
            .as_ref()
            .map(|tx| {
                tx.inner
                    .generate("GET", &format!("/i/api/2/notifications/{kind}.json"))
            })
            .as_deref(),
    });
    twr_client::set_header(
        &mut headers,
        "Referer",
        "https://x.com/notifications".into(),
    );
    let refs: Vec<(&str, &str)> = headers
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    let resp = match ctx.transport.get(&url, &refs).await {
        Ok(r) => r,
        Err(_) => {
            return (
                serde_json::json!({"error": "notifications fetch failed"}),
                5,
            )
        }
    };
    if resp.status == 429 {
        return (serde_json::json!({"error": "rate limited"}), 4);
    }
    if resp.status == 404 {
        return (
            serde_json::json!({"error": "contract drift (notifications endpoint moved)"}),
            6,
        );
    }
    // Any other non-2xx is an error, never an empty success (k8h).
    if !(200..300).contains(&resp.status) {
        let kind = twr_core::ErrorKind::from_http_status(resp.status);
        return (
            serde_json::json!({"error": format!("notifications fetch failed: HTTP {}", resp.status)}),
            kind.exit_code(),
        );
    }
    let body: serde_json::Value = serde_json::from_slice(&resp.body).unwrap_or_default();
    if std::env::var("TWR_DEBUG_DUMP").is_ok() {
        eprintln!("RAW {}", String::from_utf8_lossy(&resp.body));
    }
    let (events, tweets, next) = twr_model::parse_notifications_response(&body);
    let mut page = serde_json::json!({
        "returned": events.len(),
        "maxRequested": max,
        "hasMore": next.is_some(),
    });
    if let Some(c) = next {
        page["nextCursor"] = serde_json::json!(c);
    }
    (
        serde_json::json!({
            "events": events,
            "tweets": tweets,
            "page": page,
        }),
        0,
    )
}

/// Variables for the profile-tab ops (`UserRepliesTimeline`/`UserMedia`),
/// following agentic-x's `user_tab_variables` (LIVE-CAPTURED 2026-07-26).
/// Deliberately NOT UserTweets' `withQuickPromoteEligibilityTweetFields`
/// bundle — X validates variables strictly and the wrong bundle 404s.
fn user_tab_vars(uid: &str, count: usize) -> serde_json::Value {
    serde_json::json!({
        "userId": uid,
        "count": count,
        "includePromotedContent": false,
        "withClientEventToken": false,
        "withBirdwatchNotes": false,
        "withVoice": true,
    })
}

/// Shared user-tab timeline runner: resolve handle → id, then page one of
/// the profile-tab ops (`UserTweets` callers keep their own function;
/// `UserRepliesTimeline`/`UserMedia` come here).
async fn run_user_tab(
    opts: &OutputOptions,
    config: &twr_config::TwrConfig,
    handle: String,
    operation: &'static str,
    max: Option<usize>,
    filter: bool,
) -> (serde_json::Value, i32) {
    // One auth+transport+ctx for lookup + paging (bead vmn).
    let auth = match read_auth(opts) {
        Ok(a) => a,
        Err((AuthFail::Envelope(err), code)) => {
            return emit_fail(opts, err, code);
        }
    };
    let transport = match twr_client::WreqTransport::new_chrome() {
        Ok(t) => t,
        Err(e) => return (serde_json::json!({"error": format!("transport: {e}")}), 5),
    };
    let mut ctx = build_ctx(opts, config, &transport, &auth);
    let uid = match user_id_for_timeline(&mut ctx, &handle).await {
        Ok(id) => id,
        Err((d, c)) => return (d, c),
    };
    let count = max.unwrap_or(config.fetch.count as usize);
    let vars = user_tab_vars(&uid, count);
    let out = cli::exec::fetch_tweets_paged(
        &mut ctx,
        operation,
        count,
        None,
        vars,
        cli::instructions::for_operation(operation),
    )
    .await;
    match out {
        Ok((tweets, loop_out)) => {
            let mut fa = false;
            finish_tweets(opts, config, tweets, loop_out, max, filter, &mut fa)
        }
        Err(twr_client::PageError::RateLimited) => {
            (serde_json::json!({"tweets": [], "truncated": true}), 4)
        }
        Err(e) => (
            serde_json::json!({"error": format!("{operation} fetch failed")}),
            page_fetch_exit(&e),
        ),
    }
}

async fn run_followers(
    opts: &OutputOptions,
    config: &twr_config::TwrConfig,
    id: String,
    max: Option<usize>,
    cursor: Option<String>,
) -> (serde_json::Value, i32) {
    run_user_list(opts, config, "Followers", id, max, cursor).await
}

async fn run_following(
    opts: &OutputOptions,
    config: &twr_config::TwrConfig,
    id: String,
    max: Option<usize>,
    cursor: Option<String>,
) -> (serde_json::Value, i32) {
    run_user_list(opts, config, "Following", id, max, cursor).await
}

/// Cheap half of `followers`/`following` argument classification (issue
/// #2): `Ok(Some(id))` = already a numeric user id, `Ok(None)` = a screen
/// name to look up, `Err` = usage error. Runs BEFORE auth so a malformed
/// argument still exits 2 without credentials, exactly as before.
fn classify_user_arg(arg: &str) -> Result<Option<String>, (serde_json::Value, i32)> {
    let trimmed = arg.trim();
    if let Some(id) = cli::ids::numeric_user_id(trimmed) {
        return Ok(Some(id));
    }
    let handle = trimmed.trim_start_matches('@');
    if !cli::ids::is_screen_name(handle) {
        return Err((
            serde_json::json!({
                "error": format!("not a user id or screen name: {arg}"),
                "suggestion": "pass the numeric user id, or the screen name without the leading '@'",
            }),
            2,
        ));
    }
    Ok(None)
}

/// Resolve a `followers`/`following`/user-target argument to a numeric X
/// user id. A bare numeric id is used as is; anything else is a screen
/// name resolved through `UserByScreenName` via [`user_lookup`] on ONE
/// auth+transport+ctx (bead vmn — previously this ran the whole `run_user`
/// envelope and re-parsed the JSON only to keep its `id` field).
///
/// Three outcomes, each with its own exit code so an agent can tell them
/// apart: a numeric id (0), an argument that is neither an id nor a possible
/// screen name (2, usage error), and a screen name that names nobody (3,
/// not found).
async fn resolve_user_id(
    opts: &OutputOptions,
    config: &twr_config::TwrConfig,
    arg: &str,
) -> Result<String, (serde_json::Value, i32)> {
    match classify_user_arg(arg)? {
        Some(id) => Ok(id),
        None => {
            let auth = match read_auth(opts) {
                Ok(a) => a,
                Err((AuthFail::Envelope(err), code)) => {
                    let (data, code) = emit_fail(opts, err, code);
                    return Err((data, code));
                }
            };
            let transport = match twr_client::WreqTransport::new_chrome() {
                Ok(t) => t,
                Err(e) => {
                    return Err((serde_json::json!({"error": format!("transport: {e}")}), 5));
                }
            };
            let mut ctx = build_ctx(opts, config, &transport, &auth);
            let handle = arg.trim().trim_start_matches('@');
            user_lookup(&mut ctx, handle)
                .await
                .map(|u| u.id)
                .map_err(|(d, c)| {
                    // Keep the historic not-found suggestion for unknown
                    // handles so agents get the same recovery hint.
                    if c == 3 && d.get("error").is_some() {
                        (
                            serde_json::json!({
                                "error": format!("user @{handle} not found"),
                                "suggestion": "verify the screen name; `twr user @{handle}` must resolve first",
                            }),
                            3,
                        )
                    } else {
                        (d, c)
                    }
                })
        }
    }
}

async fn run_user_list(
    opts: &OutputOptions,
    config: &twr_config::TwrConfig,
    op: &str,
    arg: String,
    max: Option<usize>,
    cursor: Option<String>,
) -> (serde_json::Value, i32) {
    // The user id is resolved before the list is fetched: a screen name has
    // to become a numeric id, or X answers with an empty list (issue #2).
    // Numeric ids and usage errors resolve without any network; a screen
    // name is looked up through `user_lookup` on the SAME ctx the list
    // fetch then uses (bead vmn — previously `run_user` built a second
    // auth+transport+ctx and the profile round-tripped through JSON).
    let presolved = match classify_user_arg(&arg) {
        Ok(id) => id,
        Err((data, code)) => return (data, code),
    };
    let auth = match read_auth(opts) {
        Ok(a) => a,
        Err((AuthFail::Envelope(err), code)) => {
            return emit_fail(opts, err, code);
        }
    };
    let transport = match twr_client::WreqTransport::new_chrome() {
        Ok(t) => t,
        Err(e) => return (serde_json::json!({"error": format!("transport: {e}")}), 5),
    };
    let mut ctx = build_ctx(opts, config, &transport, &auth);
    let id = match presolved {
        Some(id) => id,
        None => {
            let handle = arg.trim().trim_start_matches('@');
            match user_lookup(&mut ctx, handle).await {
                Ok(u) => u.id,
                Err((d, c)) => return (d, c),
            }
        }
    };
    // POST per Python (followers/following use POST).
    let qid = ctx.query_id(op).map(|r| r.query_id).unwrap_or_default();
    let url = format!("https://x.com/i/api/graphql/{qid}/{op}");
    let count = max.unwrap_or(20).min(ctx.max_count);
    let vars =
        serde_json::json!({"userId": id, "count": count.min(40), "includePromotedContent": false});
    ctx.ensure_tx(op).await;
    let headers = twr_client::build_headers(&twr_client::HeaderInput {
        creds: &ctx.creds,
        method: "POST",
        os: twr_client::Os::current(),
        chrome_major: &ctx.chrome_major,
        user_agent: ctx.user_agent.as_deref(),
        locale: &ctx.locale,
        transaction_id: ctx
            .proof_for(op, "POST", &format!("/i/api/graphql/{qid}/{op}"))
            .as_deref(),
    });
    let refs: Vec<(&str, &str)> = headers
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    let mut body = serde_json::Map::new();
    body.insert("variables".into(), user_list_vars(vars, cursor.as_ref()));
    body.insert(
        "features".into(),
        serde_json::Value::Object(twr_graphql::compact_features(op)),
    );
    let raw = serde_json::to_vec(&body).unwrap_or_default();
    let mut resp = match ctx.transport.post_json(&url, &refs, &raw).await {
        Ok(r) => r,
        Err(_) => return (serde_json::json!({"error": "user-list fetch failed"}), 5),
    };
    // Stale queryId recovery (bead hoi): invalidate cache+memory, rotate
    // to the next candidate, retry ONCE; persistent 404 → exit 6.
    if resp.status == 404 {
        ctx.qid_after_404(op);
        let qid2 = ctx.query_id(op).map(|r| r.query_id).unwrap_or_default();
        let url2 = format!("https://x.com/i/api/graphql/{qid2}/{op}");
        let headers2 = twr_client::build_headers(&twr_client::HeaderInput {
            creds: &ctx.creds,
            method: "POST",
            os: twr_client::Os::current(),
            chrome_major: &ctx.chrome_major,
            user_agent: ctx.user_agent.as_deref(),
            locale: &ctx.locale,
            transaction_id: ctx
                .proof_for(op, "POST", &format!("/i/api/graphql/{qid2}/{op}"))
                .as_deref(),
        });
        let refs2: Vec<(&str, &str)> = headers2
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        resp = match ctx.transport.post_json(&url2, &refs2, &raw).await {
            Ok(r) => r,
            Err(_) => return (serde_json::json!({"error": "user-list fetch failed"}), 5),
        };
        ctx.note_qid_success(op, &qid2);
    }
    if resp.status == 429 {
        return (serde_json::json!({"users": [], "truncated": true}), 4);
    }
    if resp.status == 404 {
        return (
            serde_json::json!({"error": "contract drift (stale query ID)"}),
            6,
        );
    }
    // Any other non-2xx is an error, never an empty success (k8h).
    if !(200..300).contains(&resp.status) {
        let kind = twr_core::ErrorKind::from_http_status(resp.status);
        return (
            serde_json::json!({"error": format!("{op} fetch failed: HTTP {}", resp.status)}),
            kind.exit_code(),
        );
    }
    let payload: serde_json::Value = serde_json::from_slice(&resp.body).unwrap_or_default();
    if let Some((data, code)) = user_list_target_error(&payload) {
        return (data, code);
    }
    let _ = config;
    let _ = opts;
    (extract_user_list(&payload, max), 0)
}

/// Add the resume cursor to a user-list request's variables.
///
/// `--cursor` resumes where the previous page stopped, so the cursor the
/// envelope hands out is something the caller can act on.
fn user_list_vars(mut vars: serde_json::Value, cursor: Option<&String>) -> serde_json::Value {
    if let Some(c) = cursor {
        vars["cursor"] = serde_json::json!(c);
    }
    vars
}

/// Detect a payload that names no user.
///
/// X answers a `userId` it does not know without a `user.result` object (or
/// with a `UserUnavailable` one). That used to reach the caller as an empty
/// list -- the same thing a user with no followers produces -- so a typo in
/// the id was indistinguishable from an empty account.
fn user_list_target_error(payload: &serde_json::Value) -> Option<(serde_json::Value, i32)> {
    let result = payload.pointer("/data/user/result");
    let found = match result {
        Some(r) => {
            r.as_object().is_some_and(|o| !o.is_empty())
                && r.get("__typename").and_then(|t| t.as_str()) != Some("UserUnavailable")
        }
        None => false,
    };
    if found {
        return None;
    }
    Some((
        serde_json::json!({
            "error": "user not found or not visible",
            "suggestion": "verify the user id or screen name; a protected account answers without a list",
        }),
        3,
    ))
}

/// Pure extraction from a Followers/Following GraphQL payload -- split out
/// from `run_user_list` so it's unit-testable without a live transport.
///
/// Real shape (confirmed live against x.com, NASA's followers, 2026-09-16):
/// `data.user.result.timeline.timeline.instructions[type=TimelineAddEntries]
/// .entries[].content.itemContent.user_results.result` -- the same object
/// shape `twr_model::parse_user_result` already handles (`rest_id` + legacy
/// fallback, no `core{}` needed). The Bottom cursor lives on a sibling entry
/// whose `content.cursorType == "Bottom"`, exactly like the tweet timeline.
fn extract_user_list(payload: &serde_json::Value, max: Option<usize>) -> serde_json::Value {
    let instructions = payload
        .get("data")
        .and_then(|d| d.get("user"))
        .and_then(|u| u.get("result"))
        .and_then(|r| r.get("timeline"))
        .and_then(|t| t.get("timeline"))
        .and_then(|t| t.get("instructions"))
        .and_then(|i| i.as_array())
        .cloned()
        .unwrap_or_default();

    let mut users: Vec<twr_model::UserProfile> = Vec::new();
    let mut next_cursor: Option<String> = None;
    for instruction in &instructions {
        if instruction.get("type").and_then(|t| t.as_str()) != Some("TimelineAddEntries") {
            continue;
        }
        let Some(entries) = instruction.get("entries").and_then(|e| e.as_array()) else {
            continue;
        };
        for entry in entries {
            let content = entry.get("content").unwrap_or(&serde_json::Value::Null);
            if content.get("cursorType").and_then(|c| c.as_str()) == Some("Bottom") {
                // An empty cursor value means the list ended -- it is not a
                // cursor the caller can resume from.
                if let Some(v) = content.get("value").and_then(|v| v.as_str()) {
                    if !v.is_empty() {
                        next_cursor = Some(v.to_string());
                    }
                }
                continue;
            }
            let Some(result) = content
                .get("itemContent")
                .and_then(|ic| ic.get("user_results"))
                .and_then(|ur| ur.get("result"))
            else {
                continue;
            };
            if let Some(profile) = twr_model::parse_user_result(result) {
                users.push(profile);
            }
        }
    }

    // Honor --max: first page can carry more entries than requested
    // (live-found 2026-09-21: followers --max 3 returned 70 users).
    if let Some(m) = max {
        users.truncate(m);
    }
    let returned = users.len();
    // `truncated` keeps its documented meaning everywhere else in the
    // envelope: partial data from a rate limit (SCHEMA.md). A rate limit
    // never reaches here -- it returns its own `{"users": [], "truncated":
    // true}` shape with exit 4 -- so it stays false. "There is more" is
    // `hasMore` + `nextCursor`, the fields `tweet_list` and `list_list`
    // already use. This page object used to carry a bare `nextCursor` with
    // no `hasMore`, which read as "nothing more" next to a `returned` below
    // `maxRequested` (issue #2).
    let mut data = serde_json::json!({
        "users": users,
        "page": {
            "returned": returned,
            "maxRequested": max,
            "truncated": false,
        },
    });
    if let Some(cursor) = next_cursor {
        data["page"]["nextCursor"] = serde_json::Value::String(cursor);
        data["page"]["hasMore"] = serde_json::Value::Bool(true);
    }
    data
}

struct WriteArgs {
    operation: &'static str,
    text: String,
    reply_to: Option<String>,
    quote_id: Option<String>,
    images: Vec<String>,
    /// Video attachment (issue #1). Uploaded through the same cookie
    /// `upload.twitter.com/i/media/upload.json` path as `-i`, with
    /// `media_category=tweet_video` and a STATUS poll. `None` for every
    /// command but `post`.
    video: Option<String>,
    /// Poll card URI passthrough (twikit `poll_uri` → `card_uri`; see bead
    /// o1l.4.3 comment — v11 create_card itself is UNCONFIRMED, so twr only
    /// attaches caller-provisioned URIs, never mints them).
    card_uri: Option<String>,
    /// Edit target: Some(id) turns this CreateTweet call into an edit via
    /// `edit_options: {previous_tweet_id}` (twikit mechanism — same op,
    /// same endpoint, NOT a separate EditTweet mutation; see o1l.4.2).
    edit_target: Option<String>,
    idempotency_key: Option<String>,
}

async fn run_post_write(
    opts: &OutputOptions,
    config: &twr_config::TwrConfig,
    args: WriteArgs,
) -> (serde_json::Value, i32) {
    let WriteArgs {
        operation,
        text,
        reply_to,
        quote_id,
        images,
        video,
        card_uri,
        edit_target,
        idempotency_key,
    } = args;
    let idempotency_key = scoped_idempotency_key(operation, idempotency_key);
    use twr_core::{cancelled_data, dry_run_data, Decision};
    let _ = config;
    // Client-side input validation (bead 0p9): empty/whitespace text and
    // unparseable reply/quote targets are usage errors (exit 2) — they
    // must fail even on --dry-run, before budgets or the apply gate.
    if text.trim().is_empty() {
        return (
            serde_json::json!({"error": format!("{operation} text is empty or whitespace"), "outcome": "not_sent"}),
            2,
        );
    }
    for (label, target) in [
        ("reply target", reply_to.as_deref()),
        ("quote target", quote_id.as_deref()),
        ("edit target", edit_target.as_deref()),
    ] {
        if let Some(t) = target {
            if cli::ids::normalize_tweet_id(t).is_none() {
                return (
                    serde_json::json!({"error": format!("{label} is not a tweet ID or x.com URL: {t}"), "outcome": "not_sent"}),
                    2,
                );
            }
        }
    }
    // Fail CLOSED when no state dir exists (bead nku): budgets/idempotency
    // cannot be enforced, so the write is refused before any side effect.
    if let Err(e) = require_write_state() {
        return e;
    }
    // Budget BEFORE the gate: exhausted budget exits 2 without side effects.
    if let Some(path) = twr_core::budget::default_log_path() {
        let limit = twr_core::budget::effective_budget(|k| std::env::var(k).ok());
        let today = twr_core::budget::today_utc();
        if let twr_core::BudgetCheck::Deny { used, limit } =
            twr_core::budget::check(&path, &today, limit)
        {
            return (
                serde_json::json!({"error": twr_core::budget::denial_suggestion(used, limit), "outcome": "not_sent"}),
                2,
            );
        }
    }
    // Post-family cap + cooldown (2026-09-20 incident): CreateTweet-family
    // ops trip X's code-226 gate long before the general 200/day budget
    // matters. Own daily counter (TWR_POST_DAILY_BUDGET, default 10) plus a
    // min-interval gap (TWR_POST_MIN_INTERVAL_SECS, default 900s).
    {
        use twr_core::budget::PostCheck;
        let now_secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        if let Some(path) = twr_core::budget::default_post_log_path() {
            let limit = twr_core::budget::effective_post_budget(|k| std::env::var(k).ok());
            let interval = twr_core::budget::effective_post_min_interval(|k| std::env::var(k).ok());
            let today = twr_core::budget::today_utc();
            match twr_core::budget::check_post(&path, &today, limit, interval, now_secs) {
                PostCheck::DenyBudget { used, limit } => {
                    return (
                        serde_json::json!({"error": twr_core::budget::post_denial_suggestion(used, limit), "outcome": "not_sent"}),
                        2,
                    );
                }
                PostCheck::DenyCooldown { wait_secs } => {
                    return (
                        serde_json::json!({"error": twr_core::budget::post_cooldown_suggestion(wait_secs), "outcome": "not_sent"}),
                        2,
                    );
                }
                PostCheck::Allow { .. } => {}
            }
        }
    }
    // Policy BEFORE the decision table: read_only-scoped agents cannot post even with --apply.
    if !opts.policy.allows(operation) {
        return (
            serde_json::json!({"error": opts.policy.denial(operation), "outcome": "not_sent"}),
            2,
        );
    }
    // Validate -i/--video up front so even --dry-run fails fast on bad media.
    if let Err(e) = cli::write::validate_images(&images) {
        return (serde_json::json!({"error": e, "outcome": "not_sent"}), 2);
    }
    if let Some(v) = &video {
        if !v.is_empty() && !images.is_empty() {
            return (
                serde_json::json!({
                    "error": "cannot attach a video and images to the same post (X allows 4 photos OR 1 video)",
                    "outcome": "not_sent"
                }),
                2,
            );
        }
        if let Err(e) = cli::write::validate_video(v) {
            return (serde_json::json!({"error": e, "outcome": "not_sent"}), 2);
        }
    }
    // Real TTY check (bead gtg): a pipe must NOT count as a confirm —
    // `echo yes | twr post x` without --apply/--dry-run exits 2.
    let stdin_is_tty = std::io::stdin().is_terminal();
    match cli::write::gate(opts.apply, opts.dry_run, opts.no_interactive, stdin_is_tty) {
        Decision::Deny(msg) => {
            return (serde_json::json!({"error": msg, "outcome": "not_sent"}), 2)
        }
        Decision::Preview => {
            // Report which mutation WOULD be used (o1l.4.1 acceptance),
            // without touching the network. reply_to/quote_id presence
            // still needs the fail-closed note-tweet check even in
            // preview, so the reported op matches what --apply would do.
            let mut preview = dry_run_data(operation);
            let would_note = cli::write::needs_note_tweet(&text);
            preview["graphql_operation"] = serde_json::json!(if would_note {
                "CreateNoteTweet"
            } else {
                "CreateTweet"
            });
            if would_note && (reply_to.is_some() || quote_id.is_some()) {
                preview["warning"] = serde_json::json!(
                    "long-form reply/quote variables are UNCONFIRMED — --apply would fail closed"
                );
            }
            return (preview, 0);
        }
        Decision::Prompt => {
            if opts.no_interactive {
                return (
                    serde_json::json!({"error": "needs --apply or --dry-run", "outcome": "not_sent"}),
                    2,
                );
            }
            eprintln!("This will {operation} \"{text}\". Type 'yes' to proceed:");
            let mut line = String::new();
            if std::io::stdin().read_line(&mut line).is_err() || line.trim().to_lowercase() != "yes"
            {
                return (cancelled_data(operation), 0);
            }
        }
        Decision::Execute => {}
        Decision::Cancelled => return (cancelled_data(operation), 0),
    }

    // Idempotency claim (24h window, bead sxu): atomically load→pre-check→
    // insert `Prepared` under the state lock. `Prepared` is NON-blocking —
    // a crash before the send leaves a retryable state. `Sent` is written
    // separately, immediately before post_json below.
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let store_path = twr_core::idempotency::default_store_path();
    if let Some(key) = &idempotency_key {
        if let Some(p) = &store_path {
            match state_blocking(|| twr_core::idempotency::claim(p, key, now)) {
                Ok(twr_core::PreCheck::ReplayCached(result)) => {
                    return (
                        serde_json::json!({"idempotent_replay": true, "result": result}),
                        0,
                    )
                }
                Ok(twr_core::PreCheck::RefuseUnknown) => {
                    return (
                        serde_json::json!({"state": "unknown", "suggestion": twr_core::UNKNOWN_SUGGESTION}),
                        1,
                    )
                }
                Ok(twr_core::PreCheck::Proceed) => {}
                Err(e) => return (serde_json::json!({"error": e, "outcome": "not_sent"}), 2),
            }
        }
    }

    let auth = match read_auth(opts) {
        Ok(a) => a,
        Err((AuthFail::Envelope(err), code)) => {
            return emit_fail(
                opts,
                err.with_outcome(twr_core::WriteOutcome::NotSent),
                code,
            );
        }
    };
    // Arc so the per-attachment upload tasks below can each hold a clone
    // (bead a99); `ctx.transport` borrows through it unchanged.
    let transport = std::sync::Arc::new(match twr_client::WreqTransport::new_chrome() {
        Ok(t) => t,
        Err(e) => {
            return (
                serde_json::json!({"error": format!("transport: {e}"), "outcome": "not_sent"}),
                5,
            )
        }
    });
    let mut ctx = build_ctx(opts, config, transport.as_ref(), &auth);
    let has_full_cookie = auth
        .session
        .full_string
        .as_deref()
        .is_some_and(|v| !v.trim().is_empty());
    // Upload attached media (INIT→APPEND→FINALIZE each), images first then
    // the optional video. Both use the same cookie upload endpoint; video
    // differs only by `media_category=tweet_video` + the STATUS poll inside
    // `upload_media` (issue #1). File reads are async — a 128MB video must
    // not park a tokio worker — and the uploads run concurrently: up to 4
    // images are independent round-trips and `media_ids` keeps argument
    // order regardless of finish order (bead a99). APPEND segments inside
    // one upload stay ordered.
    let attachments: Vec<&String> = images.iter().chain(video.iter()).collect();
    // Phase 1 — read + validate every attachment up front, in argument
    // order, so the first local failure is reported before any upload
    // starts (same errors the serial loop produced).
    let mut uploads: Vec<(Vec<u8>, &'static str)> = Vec::with_capacity(attachments.len());
    for path in attachments {
        let data = match tokio::fs::read(path).await {
            Ok(d) => d,
            Err(_) => {
                return (
                    serde_json::json!({"error": format!("cannot read media: {path}"), "outcome": "not_sent"}),
                    7,
                )
            }
        };
        let mime = match twr_client::upload::mime_for(std::path::Path::new(path)) {
            Some(m) => m,
            None => {
                return (
                    serde_json::json!({"error": format!("unsupported media type: {path}"), "outcome": "not_sent"}),
                    2,
                )
            }
        };
        if data.len() as u64 > twr_client::upload::max_bytes_for(mime) {
            return (
                serde_json::json!({
                    "error": format!(
                        "{} too large: {path}",
                        if twr_client::upload::is_video(mime) { "video" } else { "image" }
                    )
                }),
                2,
            );
        }
        uploads.push((data, mime));
    }
    // Phase 2 — one header set for every upload (it was identical per
    // iteration) and the uploads themselves in parallel.
    let headers = twr_client::build_headers(&twr_client::HeaderInput {
        creds: &ctx.creds,
        method: "POST",
        os: twr_client::Os::current(),
        chrome_major: &ctx.chrome_major,
        user_agent: ctx.user_agent.as_deref(),
        locale: &ctx.locale,
        transaction_id: None,
    });
    let owned_headers: Vec<(String, String)> = headers
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    let mut media_ids: Vec<String> = Vec::new();
    if !uploads.is_empty() {
        let mut set = tokio::task::JoinSet::new();
        for (idx, (data, mime)) in uploads.into_iter().enumerate() {
            let transport = transport.clone();
            let hdrs = owned_headers.clone();
            set.spawn(async move {
                let refs: Vec<(&str, &str)> =
                    hdrs.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
                (
                    idx,
                    twr_client::upload::upload_media(transport.as_ref(), &refs, data, mime).await,
                )
            });
        }
        let mut results: Vec<(usize, Result<String, twr_client::upload::UploadError>)> = Vec::new();
        while let Some(joined) = set.join_next().await {
            match joined {
                Ok(r) => results.push(r),
                Err(_) => {
                    return (
                        serde_json::json!({"error": "upload failed: worker task dropped", "outcome": "not_sent"}),
                        7,
                    )
                }
            }
        }
        // Re-order by argument position, then apply the same error mapping
        // the serial loop used — first failure in argument order wins.
        results.sort_by_key(|(i, _)| *i);
        for (_, res) in results {
            match res {
                Ok(id) => media_ids.push(id),
                Err(e) => {
                    let (kind, code) = match e {
                        // A processing timeout or server-side transcode failure is
                        // not a transport problem — surface it as such so the
                        // message reads as actionable, not a generic upload error.
                        twr_client::upload::UploadError::ProcessingTimeout { .. }
                        | twr_client::upload::UploadError::ProcessingFailed(_) => {
                            ("media processing", 4)
                        }
                        _ => ("upload", 7),
                    };
                    return (
                        serde_json::json!({"error": format!("{kind} failed: {e}"), "outcome": "not_sent"}),
                        code,
                    );
                }
            }
        }
    }
    let quote_url = quote_id
        .as_deref()
        .and_then(cli::ids::normalize_tweet_id)
        .map(|id| format!("https://x.com/i/status/{id}"));
    let reply_norm = reply_to.as_deref().and_then(cli::ids::normalize_tweet_id);
    if reply_to.is_some() && reply_norm.is_none() {
        return (
            serde_json::json!({"error": "not a tweet ID or URL", "outcome": "not_sent"}),
            2,
        );
    }
    // edit_target goes through the same URL→id normalization as
    // reply/quote — validation accepted URLs but the raw string was sent
    // as previous_tweet_id, guaranteeing a server rejection.
    let edit_norm = edit_target
        .as_deref()
        .and_then(cli::ids::normalize_tweet_id);
    if edit_target.is_some() && edit_norm.is_none() {
        return (
            serde_json::json!({"error": "edit target is not a tweet ID or x.com URL", "outcome": "not_sent"}),
            2,
        );
    }
    // Length-based routing (o1l.4.1): standard-length text stays on
    // CreateTweet unconditionally (regression guard — see
    // `note_tweet_regression_tests` below); over-threshold text routes to
    // CreateNoteTweet for BOTH post and quote (PR #64's lesson: #60 only
    // routed create_tweet and left long quote tweets 186-failing).
    // reply/quote long-form vars are UNCONFIRMED (Rettiwt postNote has no
    // reply/quote path) — fail closed with a clear usage error rather than
    // guess a shape and silently corrupt or drop the target.
    let graphql_op = if cli::write::needs_note_tweet(&text) {
        "CreateNoteTweet"
    } else {
        "CreateTweet"
    };
    let vars = if graphql_op == "CreateNoteTweet" {
        match cli::write::note_tweet_vars(
            &text,
            &media_ids,
            reply_norm.as_deref(),
            quote_url.as_deref(),
        ) {
            Ok(v) => v,
            Err(e) => return (serde_json::json!({"error": e, "outcome": "not_sent"}), 2),
        }
    } else {
        cli::write::create_tweet_vars_full(
            &text,
            reply_norm.as_deref(),
            quote_url.as_deref(),
            &media_ids,
            card_uri.as_deref(),
            edit_norm.as_deref(),
        )
    };
    let qid = ctx
        .query_id(graphql_op)
        .map(|r| r.query_id)
        .unwrap_or_default();
    let path = format!("/i/api/graphql/{qid}/{graphql_op}");
    let url = format!("https://x.com{path}");
    // CreateTweet is a gated op: X silently drops it (HTTP 200, no rest_id)
    // without a transaction id. ensure_tx is a no-op for ungated ops.
    ctx.ensure_tx(graphql_op).await;
    let tid = ctx.proof_for(graphql_op, "POST", &path);
    let headers = twr_client::build_headers(&twr_client::HeaderInput {
        creds: &ctx.creds,
        method: "POST",
        os: twr_client::Os::current(),
        chrome_major: &ctx.chrome_major,
        user_agent: ctx.user_agent.as_deref(),
        locale: &ctx.locale,
        transaction_id: tid.as_deref(),
    });
    let refs: Vec<(&str, &str)> = headers
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    let mut body = serde_json::Map::new();
    body.insert("variables".into(), vars);
    body.insert(
        "features".into(),
        serde_json::Value::Object(twr_graphql::compact_features(graphql_op)),
    );
    let raw = serde_json::to_vec(&body).unwrap_or_default();
    // Ban-risk throttle (bead o1l.6): per-op token bucket from
    // endpoints.yaml rps/burst — best-effort wait, never fatal.
    cli::exec::throttle_wait(&mut ctx.throttle, graphql_op).await;
    // Idempotency: mark `Sent` IMMEDIATELY before the wire (bead sxu) —
    // a crash from here on leaves "in flight, do not auto-retry"; every
    // earlier exit leaves only `Prepared` (retryable). FAIL CLOSED: if the
    // `Sent` state cannot be persisted we must not send — an untracked
    // in-flight write is exactly the double-post hazard the state exists
    // to prevent (bead 11c).
    if let Err(e) = idem_set(
        &store_path,
        idempotency_key.as_deref(),
        twr_core::WriteState::Sent,
        None,
        now,
    ) {
        return (
            serde_json::json!({"error": format!("could not persist idempotency state; refusing to send: {e}"), "outcome": "not_sent"}),
            5,
        );
    }
    // Reserve budgets atomically at send time (bead nku): check+increment
    // under the state lock so concurrent invocations cannot both pass.
    // post/reply/quote/edit are all CreateTweet-family → post cap applies.
    if let Err(e) = reserve_budgets_at_send(true) {
        mark_prepared(&store_path, idempotency_key.as_deref(), now);
        return e;
    }
    let resp = match ctx.transport.post_json(&url, &refs, &raw).await {
        Ok(r) => r,
        Err(_) => {
            mark_unknown(&store_path, idempotency_key.as_deref());
            return (
                serde_json::json!({"state": "unknown", "suggestion": twr_core::UNKNOWN_SUGGESTION}),
                1,
            );
        }
    };
    if std::env::var("TWR_DEBUG_DUMP").is_ok() {
        eprintln!(
            "HTTP {} :: {}",
            resp.status,
            String::from_utf8_lossy(&resp.body)
        );
    }
    if resp.status == 429 {
        mark_prepared(&store_path, idempotency_key.as_deref(), now);
        return (
            serde_json::json!({"error": "rate limited", "outcome": "rejected"}),
            4,
        );
    }
    if !(200..300).contains(&resp.status) {
        mark_http_write_result(&store_path, idempotency_key.as_deref(), now, resp.status);
        return (
            serde_json::json!({"error": format!("post failed: HTTP {}", resp.status), "outcome": write_http_outcome(resp.status)}),
            twr_core::ErrorKind::from_http_status(resp.status).exit_code(),
        );
    }
    let payload: serde_json::Value = serde_json::from_slice(&resp.body).unwrap_or_default();
    // Inner data.errors on HTTP 200: X puts mutation rejections (rate
    // limits 88/348/349, automated-behavior 226, duplicates 187, length 186)
    // INSIDE the body rather than failing the transport (live-confirmed
    // 2026-09-16: plain `twr post` got HTTP 200 + `{"data":{},"errors":
    // [{"code":226,..."This request looks like it might be automated..."}]}`
    // for env-only auth pastes, exactly matching upstream SKILL.md's
    // documented Method-C write caveat). Classify BEFORE looking for
    // rest_id, so the message/suggestion/exit code describe the actual
    // server verdict instead of "unexpected response shape".
    if let Some(errors) = payload.get("errors").and_then(|e| e.as_array()) {
        if let Some(first) = errors.first() {
            let code = first.get("code").and_then(|c| c.as_i64()).unwrap_or(-1);
            let message = first
                .get("message")
                .and_then(|m| m.as_str())
                .unwrap_or("mutation rejected");
            // Edit-eligibility taxonomy (o1l.4.2): not-eligible /
            // window-expired / count-exhausted are all permission-shaped
            // server rejections → exit 4 with retryable:false and a
            // DISTINCT code/message/suggestion each (never one generic
            // edit_failed). Detection is message-substring based because
            // X has no stable numeric code per case. Same exit-4 family
            // covers CreateNoteTweet Premium-gating (sibling convention).
            if operation == "edit" {
                if let Some((ecode, esuggest)) = cli::write::classify_edit_rejection(message) {
                    mark_prepared(&store_path, idempotency_key.as_deref(), now);
                    return (
                        serde_json::json!({"error": format!("edit rejected ({ecode}): {message}"),
                            "code": ecode, "suggestion": esuggest, "retryable": false, "outcome": "rejected"}),
                        4,
                    );
                }
            }
            // Premium-ineligibility for CreateNoteTweet maps to exit 4
            // (forbidden), matching the sibling EditTweet bead's convention
            // for "X rejected this because the account is not eligible"
            // (a permission/policy-shaped rejection, not a transient one).
            if graphql_op == "CreateNoteTweet"
                && (message.to_lowercase().contains("premium")
                    || message.to_lowercase().contains("not eligible")
                    || message.to_lowercase().contains("subscri"))
            {
                let err = twr_core::TwrError::new(
                    twr_core::ErrorKind::ForbiddenRateLimited,
                    format!("long-form post rejected — account not eligible for CreateNoteTweet (X code {code}): {message}"),
                );
                mark_prepared(&store_path, idempotency_key.as_deref(), now);
                return (
                    serde_json::json!({"error": err.message, "outcome": "rejected"}),
                    4,
                );
            }
            let kind = twr_core::ErrorKind::from_api_code(code);
            let err = if code == 226 {
                if has_full_cookie {
                    twr_core::TwrError::new(
                        kind,
                        "write rejected as automated behavior (X code 226): cookie context is FULL but X still flagged this write — the ACCOUNT is rate-shaped, not the session. Back off for hours, do NOT paste the same cookie again (it changes nothing), test further writes on a throwaway account, and check `twr user-posts` before retrying to avoid a double-post",
                    )
                } else {
                    twr_core::TwrError::new(
                        kind,
                        "write rejected as automated behavior (X code 226): this session uses env-only auth (auth_token+ct0 pair, no full cookie context) — re-login with full browser cookies (Method B) or a fresh full-cookie paste, then retry once",
                    )
                }
            } else {
                twr_core::TwrError::new(kind, format!("write rejected (X code {code}): {message}"))
            };
            mark_prepared(&store_path, idempotency_key.as_deref(), now);
            return (
                serde_json::json!({"error": err.message, "outcome": "rejected"}),
                kind.exit_code(),
            );
        }
    }
    // CreateNoteTweet: tolerate all three envelope shapes seen in the wild
    // (create_tweet / notetweet_create / create_note_tweet) and FAIL
    // CLOSED on no confirmation — an empty tweet_results here is the
    // documented silent-failure mode (missing disallowed_reply_options),
    // never treated as a false success (PR #65 lesson).
    if graphql_op == "CreateNoteTweet" {
        let Some(new_id) = cli::write::parse_note_tweet_id(&payload) else {
            // Ambiguous: HTTP 200 but no confirmation — the write may or
            // may not have landed. Honest state is `unknown` (bead sxu).
            mark_unknown(&store_path, idempotency_key.as_deref());
            return (
                serde_json::json!({"error": "long-form post returned no confirmation (empty tweet_results across all known envelope shapes) — the write may or may not have landed; check `twr user-posts` before retrying to avoid a double-post", "outcome": "unknown"}),
                6,
            );
        };
        let u01 = (now % 1000) as f64 / 1000.0;
        tokio::time::sleep(std::time::Duration::from_secs_f64(
            cli::write::write_delay_secs(u01),
        ))
        .await;
        // Budgets were RESERVED at send time (bead nku) — no double count.
        if let Err(e) = idem_set(
            &store_path,
            idempotency_key.as_deref(),
            twr_core::WriteState::Acknowledged,
            Some(serde_json::json!({"id": new_id})),
            now,
        ) {
            eprintln!("twr: write landed but idempotency ack failed: {e}");
        }
        return (
            serde_json::json!({"id": new_id, "operation": operation, "graphql_operation": "CreateNoteTweet"}),
            0,
        );
    }
    // Edit success: X mints a NEW tweet id per edit (edit history chain)
    // — surface it as {id (new), previous_tweet_id, operation: "edit"} so
    // the caller edits the CURRENT version next time (editing a superseded
    // id fails; GetXAPI docs, weakest source but matches the chain model).
    // Cache: re-upsert the returned body when present so the SQLite entity
    // cache never serves the pre-edit text stale (twr-cache has upsert only,
    // no delete — a partial body is never written).
    if operation == "edit" {
        let result = payload.pointer("/data/create_tweet/tweet_results/result");
        let new_id_opt: Option<String> = result
            .and_then(|r| r.get("rest_id"))
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let Some(new_id) = new_id_opt else {
            // HTTP 200 but no new id — ambiguous; `unknown` (bead sxu).
            mark_unknown(&store_path, idempotency_key.as_deref());
            return (
                serde_json::json!({"error": "edit returned no new tweet id (unexpected response shape)", "outcome": "unknown"}),
                6,
            );
        };
        if let Some(path) = twr_cache::default_db_path() {
            if let Ok(conn) = twr_cache::open(&path) {
                if let Some(t) =
                    result.and_then(|r| serde_json::from_value::<twr_model::Tweet>(r.clone()).ok())
                {
                    let _ = twr_cache::upsert_tweet(&conn, &t);
                }
            }
        }
        let u01 = (now % 1000) as f64 / 1000.0;
        tokio::time::sleep(std::time::Duration::from_secs_f64(
            cli::write::write_delay_secs(u01),
        ))
        .await;
        if let Err(e) = idem_set(
            &store_path,
            idempotency_key.as_deref(),
            twr_core::WriteState::Acknowledged,
            Some(serde_json::json!({"id": new_id})),
            now,
        ) {
            eprintln!("twr: write landed but idempotency ack failed: {e}");
        }
        let prev = edit_norm.clone().unwrap_or_default();
        return (
            serde_json::json!({"id": new_id, "previous_tweet_id": prev, "operation": "edit"}),
            0,
        );
    }
    let result = payload.pointer("/data/create_tweet/tweet_results/result");
    // rest_id location is NOT stable across sessions/contexts (live-proven
    // 2026-09-16 across three different response shapes in one session):
    //
    // 1. Full result (flat, as the Python original documents):
    //    data.create_tweet.tweet_results.result.rest_id
    // 2. TweetWithVisibilityResults wrapper (unprivileged/edit-control path):
    //    data.create_tweet.tweet_results.result.tweet.rest_id, alongside
    //    sibling keys like edit_control:{edit_tweet_ids:[...]} whose
    //    [0] is ALSO a valid new-tweet id when rest_id is missing.
    // 3. Bare success (data.create_tweet.tweet_results == {}): X accepted
    //    the tweet (it appears in user-posts seconds later) but returned NO
    //    id in ANY field. There is genuinely nothing to extract — the only
    //    honest options are (a) report success-without-id and let the caller
    //    reconcile via user-posts, or (b) keep failing. This port chooses
    //    (a): emit ok:true with "id":null plus id_status:"unresolved" so an
    //    agent never misreads it as a failure to retry blindly (which WOULD
    //    double-post), nor as a failure at all.
    //
    // Try, in order: flat rest_id, .tweet.rest_id, edit_tweet_ids[0].
    let new_id_opt: Option<String> = result
        .and_then(|r| r.get("rest_id"))
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| {
            result
                .and_then(|r| r.get("tweet"))
                .and_then(|t| t.get("rest_id"))
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        })
        .or_else(|| {
            payload
                .pointer("/data/create_tweet/tweet_results/result/edit_control/edit_tweet_ids/0")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        });
    let Some(new_id) = new_id_opt else {
        // Shape 3 (bare success): accepted but id-less. Emit an honest
        // success-without-id rather than a fake failure (which an agent
        // would retry into a double-post) or a fake `{"id":""}` success.
        // Still Acknowledge the key (bead sxu): the server accepted, and a
        // cached replay must return the same unresolved-id result rather
        // than re-posting.
        if let Err(e) = idem_set(
            &store_path,
            idempotency_key.as_deref(),
            twr_core::WriteState::Acknowledged,
            Some(serde_json::json!({"id": null, "id_status": "unresolved"})),
            now,
        ) {
            eprintln!("twr: write landed but idempotency ack failed: {e}");
        }
        return (
            serde_json::json!({"id": null, "id_status": "unresolved", "operation": operation, "note": "X accepted the tweet but returned no id; reconcile via user-posts before assuming it did not land"}),
            0,
        );
    };
    if new_id.is_empty() {
        // HTTP 2xx, no data.errors, but still no usable rest_id — ambiguous
        // whether the write landed. `unknown`, never a success-shaped lie.
        mark_unknown(&store_path, idempotency_key.as_deref());
        return (
            serde_json::json!({"error": "post returned no tweet id (unexpected create_tweet response shape)", "outcome": "unknown"}),
            6,
        );
    }
    // Jittered write delay (1.5–4s).
    let u01 = (now % 1000) as f64 / 1000.0;
    tokio::time::sleep(std::time::Duration::from_secs_f64(
        cli::write::write_delay_secs(u01),
    ))
    .await;
    // Budgets were RESERVED at send time (bead nku) — no double count.
    if let Err(e) = idem_set(
        &store_path,
        idempotency_key.as_deref(),
        twr_core::WriteState::Acknowledged,
        Some(serde_json::json!({"id": new_id})),
        now,
    ) {
        eprintln!("twr: write landed but idempotency ack failed: {e}");
    }
    (serde_json::json!({"id": new_id, "operation": operation}), 0)
}

/// Run a blocking state-file critical section (budget reserve / idempotency
/// claim+upsert) without parking a tokio worker: `block_in_place` hands the
/// worker's other tasks to a replacement thread on the multi-thread runtime
/// `#[tokio::main]` builds. Off-runtime or on a current-thread runtime
/// (unit tests) it just runs inline — the lock retry inside can sleep
/// ~5s under contention and must not stall scheduling (bead c83-e).
fn state_blocking<T>(f: impl FnOnce() -> T) -> T {
    let multi_thread = tokio::runtime::Handle::try_current()
        .is_ok_and(|h| h.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread);
    if multi_thread {
        tokio::task::block_in_place(f)
    } else {
        f()
    }
}

/// Set one idempotency entry's state under the state lock (bead sxu/nku):
/// load→prune→insert→atomic-save in a single critical section, so
/// concurrent writers cannot lose each other's transitions.
fn idem_set(
    store_path: &Option<std::path::PathBuf>,
    key: Option<&str>,
    state: twr_core::WriteState,
    result: Option<serde_json::Value>,
    now: u64,
) -> Result<(), String> {
    if let (Some(p), Some(key)) = (store_path, key) {
        state_blocking(|| {
            twr_core::idempotency::upsert(
                p,
                key,
                twr_core::IdempotencyEntry {
                    state,
                    created_at_secs: now,
                    result,
                },
            )
        })
    } else {
        Ok(())
    }
}

/// Transport-level failure AFTER the request may have been sent: the
/// honest state is `unknown` — never auto-retry (bead sxu). Persistence
/// failures here are logged, not propagated: the caller is already on an
/// error path and the entry staying `Sent` still refuses auto-retry.
fn mark_unknown(store_path: &Option<std::path::PathBuf>, key: Option<&str>) {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    if let Err(e) = idem_set(store_path, key, twr_core::WriteState::Unknown, None, now) {
        eprintln!("twr: could not persist idempotency state: {e}");
    }
}

/// A DEFINITE failure (server answered: HTTP error status or an in-body
/// `data.errors` rejection, auth failure before send is handled by never
/// reaching `Sent`): nothing was applied, so the key returns to
/// `Prepared` — retryable, never a false "in flight" (bead sxu).
fn mark_prepared(store_path: &Option<std::path::PathBuf>, key: Option<&str>, now: u64) {
    if let Err(e) = idem_set(store_path, key, twr_core::WriteState::Prepared, None, now) {
        eprintln!("twr: could not persist idempotency state: {e}");
    }
}

/// Scope a caller-supplied idempotency key to the operation: the same key
/// string reused across DIFFERENT writes must not replay a foreign result
/// (e.g. a `post` ack replayed for `delete` reporting success while the
/// delete never ran). Applied once per runner so claim + every mark_*
/// downstream share the scoped key.
fn scoped_idempotency_key(op: &str, key: Option<String>) -> Option<String> {
    key.map(|k| format!("{op}:{k}"))
}

/// The server ANSWERED a sent write with a non-2xx status. 5xx is
/// ambiguous — the mutation may have landed — so the key must go to
/// `Unknown` (same-key retry refused) to match the `outcome:"unknown"`
/// envelope. 4xx/404 are definite refusals → back to `Prepared`.
fn mark_http_write_result(
    store_path: &Option<std::path::PathBuf>,
    key: Option<&str>,
    now: u64,
    status: u16,
) {
    if status >= 500 {
        mark_unknown(store_path, key);
    } else {
        mark_prepared(store_path, key, now);
    }
}

/// Reserve the general mutation budget AND (for post-family ops) the
/// post cap+cooldown atomically at send time (bead nku). Call ONLY on the
/// real-execute path, immediately before the mutation POST. `Deny` maps
/// to exit 2; state errors fail closed too.
fn reserve_budgets_at_send(post_family: bool) -> Result<(), (serde_json::Value, i32)> {
    let today = twr_core::budget::today_utc();
    let now_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    if let Some(path) = twr_core::budget::default_log_path() {
        let limit = twr_core::budget::effective_budget(|k| std::env::var(k).ok());
        match state_blocking(|| twr_core::budget::reserve(&path, &today, limit)) {
            Ok(twr_core::BudgetCheck::Allow { .. }) => {}
            Ok(twr_core::BudgetCheck::Deny { used, limit }) => {
                return Err((
                    serde_json::json!({"error": twr_core::budget::denial_suggestion(used, limit), "outcome": "not_sent"}),
                    2,
                ));
            }
            Err(e) => return Err((serde_json::json!({"error": e, "outcome": "not_sent"}), 2)),
        }
    }
    if post_family {
        if let Some(path) = twr_core::budget::default_post_log_path() {
            let limit = twr_core::budget::effective_post_budget(|k| std::env::var(k).ok());
            let interval = twr_core::budget::effective_post_min_interval(|k| std::env::var(k).ok());
            match state_blocking(|| {
                twr_core::budget::reserve_post(&path, &today, limit, interval, now_secs)
            }) {
                Ok(twr_core::budget::PostCheck::Allow { .. }) => {}
                Ok(twr_core::budget::PostCheck::DenyBudget { used, limit }) => {
                    return Err((
                        serde_json::json!({"error": twr_core::budget::post_denial_suggestion(used, limit), "outcome": "not_sent"}),
                        2,
                    ));
                }
                Ok(twr_core::budget::PostCheck::DenyCooldown { wait_secs }) => {
                    return Err((
                        serde_json::json!({"error": twr_core::budget::post_cooldown_suggestion(wait_secs), "outcome": "not_sent"}),
                        2,
                    ));
                }
                Err(e) => return Err((serde_json::json!({"error": e, "outcome": "not_sent"}), 2)),
            }
        }
    }
    Ok(())
}

/// Fail-closed state-dir gate for EVERY write runner (bead nku): without
/// HOME/USERPROFILE/TWR_STATE_DIR the safety budgets cannot be enforced,
/// so the write is refused BEFORE any side effect. Returns the error
/// tuple on failure.
fn require_write_state() -> Result<(), (serde_json::Value, i32)> {
    match twr_core::budget::require_state_dir() {
        Ok(_) => Ok(()),
        Err(e) => Err((serde_json::json!({"error": e, "outcome": "not_sent"}), 2)),
    }
}

// ── engagement/management writes (bead 3.4.4) ────────────────────────────

/// Operation descriptor for the engagement writes.
struct EngageOp {
    op: &'static str,
    use_friendships: bool,
}

/// 1.1 REST path for one mute/block subcommand: mute rides
/// `mutes/users/create|destroy`, block rides `blocks/create|destroy`
/// (deck v1.1.json; form-POST like follow/unfollow). There is NO GraphQL
/// MuteUser/BlockUser op in any reference — do not add one.
fn mute_block_rest_path(cmd: &str) -> Option<&'static str> {
    match cmd {
        "mute" => Some("mutes/users/create"),
        "unmute" => Some("mutes/users/destroy"),
        "block" => Some("blocks/create"),
        "unblock" => Some("blocks/destroy"),
        _ => None,
    }
}

/// Engagement writes whose target is a user rather than a tweet.
fn is_user_target_cmd(cmd: &str) -> bool {
    matches!(
        cmd,
        "follow" | "unfollow" | "mute" | "unmute" | "block" | "unblock"
    )
}

/// Map subcommand to GraphQL op (or 1.1 friendships endpoint).
fn engage_op_of(cmd: &str) -> EngageOp {
    match cmd {
        "pin" => EngageOp {
            op: "PinTweet",
            use_friendships: false,
        },
        "unpin" => EngageOp {
            op: "UnpinTweet",
            use_friendships: false,
        },
        "delete" => EngageOp {
            op: "DeleteTweet",
            use_friendships: false,
        },
        "like" => EngageOp {
            op: "FavoriteTweet",
            use_friendships: false,
        },
        "unlike" => EngageOp {
            op: "UnfavoriteTweet",
            use_friendships: false,
        },
        "retweet" => EngageOp {
            op: "CreateRetweet",
            use_friendships: false,
        },
        "unretweet" => EngageOp {
            op: "DeleteRetweet",
            use_friendships: false,
        },
        "bookmark" => EngageOp {
            op: "CreateBookmark",
            use_friendships: false,
        },
        "unbookmark" => EngageOp {
            op: "DeleteBookmark",
            use_friendships: false,
        },
        "follow" => EngageOp {
            op: "friendships/create",
            use_friendships: true,
        },
        _ => EngageOp {
            op: "friendships/destroy",
            use_friendships: true,
        },
    }
}

async fn run_engage(
    opts: &OutputOptions,
    config: &twr_config::TwrConfig,
    cmd: &'static str,
    target_id: String,
    idempotency_key: Option<String>,
    preview: Option<String>,
) -> (serde_json::Value, i32) {
    let idempotency_key = scoped_idempotency_key(cmd, idempotency_key);
    // Tweet-target ops (like/retweet/bookmark/delete/pin/…): normalize a
    // status URL or bare id up front — a junk target must fail as a usage
    // error even on --dry-run, before budgets/idempotency are consumed.
    // User-target cmds resolve screen names later (needs network).
    let target_id = if is_user_target_cmd(cmd) {
        target_id
    } else {
        match cli::ids::normalize_tweet_id(&target_id) {
            Some(id) => id,
            None => {
                return (
                    serde_json::json!({"error": format!("{cmd} target is not a tweet ID or x.com URL: {target_id}"), "outcome": "not_sent"}),
                    2,
                )
            }
        }
    };
    use twr_core::{cancelled_data, dry_run_data, Decision};
    // Fail CLOSED when no state dir exists (bead nku).
    if let Err(e) = require_write_state() {
        return e;
    }
    if let Some(path) = twr_core::budget::default_log_path() {
        let limit = twr_core::budget::effective_budget(|k| std::env::var(k).ok());
        let today = twr_core::budget::today_utc();
        if let twr_core::BudgetCheck::Deny { used, limit } =
            twr_core::budget::check(&path, &today, limit)
        {
            return (
                serde_json::json!({"error": twr_core::budget::denial_suggestion(used, limit), "outcome": "not_sent"}),
                2,
            );
        }
    }
    if !opts.policy.allows(cmd) {
        return (
            serde_json::json!({"error": opts.policy.denial(cmd), "outcome": "not_sent"}),
            2,
        );
    }
    let stdin_is_tty = std::io::stdin().is_terminal();
    match cli::write::gate(opts.apply, opts.dry_run, opts.no_interactive, stdin_is_tty) {
        Decision::Deny(msg) => {
            return (serde_json::json!({"error": msg, "outcome": "not_sent"}), 2)
        }
        Decision::Preview => return (dry_run_data(cmd), 0),
        Decision::Prompt => {
            eprintln!("This will {cmd} \"{target_id}\". Type 'yes' to proceed:");
            let mut line = String::new();
            if std::io::stdin().read_line(&mut line).is_err() || line.trim().to_lowercase() != "yes"
            {
                return (cancelled_data(cmd), 0);
            }
        }
        Decision::Execute => {}
        Decision::Cancelled => return (cancelled_data(cmd), 0),
    }

    // follow/unfollow/mute/unmute/block/unblock take a user: a screen name
    // has to become a numeric id first, or X rejects the write with a 403
    // that looks like API drift.
    let target_id = if is_user_target_cmd(cmd) {
        match resolve_user_id(opts, config, &target_id).await {
            Ok(id) => id,
            // Resolution failed before any mutation was sent — annotate
            // the outcome the shared read-side helper doesn't know about.
            Err((mut d, c)) => {
                if d.get("outcome").is_none() {
                    d["outcome"] = serde_json::json!("not_sent");
                }
                return (d, c);
            }
        }
    } else {
        target_id
    };

    // Delete always previews (text prefix + id) even with --apply (§5.5).
    if cmd == "delete" {
        if let Some(p) = preview {
            eprintln!("delete preview: {p} (id {target_id})");
        } else {
            eprintln!("delete preview: id {target_id}");
        }
    }

    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let store_path = twr_core::idempotency::default_store_path();
    // Idempotency claim → `Prepared` (bead sxu): non-blocking until `Sent`
    // is written immediately before the mutation POST below.
    if let Some(key) = &idempotency_key {
        if let Some(p) = &store_path {
            match state_blocking(|| twr_core::idempotency::claim(p, key, now)) {
                Ok(twr_core::PreCheck::ReplayCached(result)) => {
                    return (
                        serde_json::json!({"idempotent_replay": true, "result": result}),
                        0,
                    )
                }
                Ok(twr_core::PreCheck::RefuseUnknown) => {
                    return (
                        serde_json::json!({"state": "unknown", "suggestion": twr_core::UNKNOWN_SUGGESTION}),
                        1,
                    )
                }
                Ok(twr_core::PreCheck::Proceed) => {}
                Err(e) => return (serde_json::json!({"error": e, "outcome": "not_sent"}), 2),
            }
        }
    }

    let auth = match read_auth(opts) {
        Ok(a) => a,
        Err((AuthFail::Envelope(err), code)) => {
            return emit_fail(
                opts,
                err.with_outcome(twr_core::WriteOutcome::NotSent),
                code,
            );
        }
    };
    let transport = match twr_client::WreqTransport::new_chrome() {
        Ok(t) => t,
        Err(e) => {
            return (
                serde_json::json!({"error": format!("transport: {e}"), "outcome": "not_sent"}),
                5,
            )
        }
    };
    let mut ctx = build_ctx(opts, config, &transport, &auth);
    let desc = engage_op_of(cmd);
    // Ban-risk throttle (bead o1l.6): per-op token bucket from
    // endpoints.yaml rps/burst — best-effort wait, never fatal. Keyed by
    // the CLI op name (mute/block/… ride 1.1 REST with no GraphQL op, so
    // they get their own entries rather than sharing one bucket).
    cli::exec::throttle_wait(&mut ctx.throttle, cmd).await;
    // `Sent` immediately before the wire + atomic general-budget reserve
    // (beads sxu/nku). Engage ops are NOT post-family → no post cap.
    // FAIL CLOSED on persistence error (bead 11c).
    if let Err(e) = idem_set(
        &store_path,
        idempotency_key.as_deref(),
        twr_core::WriteState::Sent,
        None,
        now,
    ) {
        return (
            serde_json::json!({"error": format!("could not persist idempotency state; refusing to send: {e}"), "outcome": "not_sent"}),
            5,
        );
    }
    if let Err(e) = reserve_budgets_at_send(false) {
        mark_prepared(&store_path, idempotency_key.as_deref(), now);
        return e;
    }
    // Returns Ok(()) on a confirmed mutation, or Err((message, exit_code,
    // ambiguous)) — ambiguous=true means transport-level failure where the
    // write MAY have landed (idempotency → `unknown`); false means a
    // definite server rejection (→ back to `prepared`).
    let outcome: Result<(), (String, i32, bool)> = if desc.use_friendships {
        // 1.1 friendships form-POST (follow/unfollow), mirrors Python.
        let url = format!("https://x.com/i/api/1.1/{}.json", desc.op);
        let headers = twr_client::build_headers(&twr_client::HeaderInput {
            creds: &ctx.creds,
            method: "POST",
            os: twr_client::Os::current(),
            chrome_major: &ctx.chrome_major,
            user_agent: ctx.user_agent.as_deref(),
            locale: &ctx.locale,
            transaction_id: None,
        });
        let mut refs: Vec<(&str, &str)> = headers
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        refs.push(("Content-Type", "application/x-www-form-urlencoded"));
        let body = format!("user_id={target_id}&include_profile_interstitial_type=1");
        match ctx.transport.post_json(&url, &refs, body.as_bytes()).await {
            Ok(r) => {
                if (200..300).contains(&r.status) {
                    Ok(())
                } else {
                    Err((
                        format!("{cmd} failed: HTTP {}", r.status),
                        twr_core::ErrorKind::from_http_status(r.status).exit_code(),
                        r.status >= 500,
                    ))
                }
            }
            Err(_) => Err((format!("{cmd} failed: transport error"), 5, true)),
        }
    } else if let Some(rest_path) = mute_block_rest_path(cmd) {
        // Mute/block ride the 1.1 REST endpoints (no GraphQL op exists) —
        // same form-POST shape as follow/unfollow, different path.
        let url = format!("https://x.com/i/api/1.1/{rest_path}.json");
        let headers = twr_client::build_headers(&twr_client::HeaderInput {
            creds: &ctx.creds,
            method: "POST",
            os: twr_client::Os::current(),
            chrome_major: &ctx.chrome_major,
            user_agent: ctx.user_agent.as_deref(),
            locale: &ctx.locale,
            transaction_id: None,
        });
        let mut refs: Vec<(&str, &str)> = headers
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        refs.push(("Content-Type", "application/x-www-form-urlencoded"));
        let body = format!("user_id={target_id}&include_profile_interstitial_type=1");
        match ctx.transport.post_json(&url, &refs, body.as_bytes()).await {
            Ok(r) => {
                if (200..300).contains(&r.status) {
                    Ok(())
                } else {
                    Err((
                        format!("{cmd} failed: HTTP {}", r.status),
                        twr_core::ErrorKind::from_http_status(r.status).exit_code(),
                        r.status >= 500,
                    ))
                }
            }
            Err(_) => Err((format!("{cmd} failed: transport error"), 5, true)),
        }
    } else {
        match cli::exec::post_engage_graphql(&mut ctx, desc.op, &target_id, cmd).await {
            Ok(post) => {
                let r = &post.response;
                if r.status == 429 {
                    mark_prepared(&store_path, idempotency_key.as_deref(), now);
                    return (
                        serde_json::json!({"error": "rate limited", "outcome": "rejected"}),
                        4,
                    );
                }
                if !(200..300).contains(&r.status) {
                    mark_http_write_result(&store_path, idempotency_key.as_deref(), now, r.status);
                    let kind = twr_core::ErrorKind::from_http_status(post.response.status);
                    let mut data = cli::exec::engage_failure_data(&ctx, cmd, desc.op, &post);
                    data["outcome"] = serde_json::json!(write_http_outcome(post.response.status));
                    return (data, kind.exit_code());
                }
                // Inner data.errors on HTTP 200: X puts mutation rejections
                // (88/348/349/226/187/186) INSIDE the body (live-confirmed
                // 2026-09-16 on the post path). A 200 whose body carries an
                // error envelope is NOT a success — classify it here so undo
                // ops (delete/unlike/unretweet/unbookmark/unfollow) can't
                // report ok:true for a no-op (found live: delete on a
                // nonexistent tweet id returned ok:true).
                let payload: serde_json::Value =
                    serde_json::from_slice(&r.body).unwrap_or_default();
                if let Some(errors) = payload.get("errors").and_then(|e| e.as_array()) {
                    if let Some(first) = errors.first() {
                        let code = first.get("code").and_then(|c| c.as_i64()).unwrap_or(-1);
                        let message = first
                            .get("message")
                            .and_then(|m| m.as_str())
                            .unwrap_or("mutation rejected");
                        let kind = twr_core::ErrorKind::from_api_code(code);
                        let err = if code == 226 {
                            twr_core::TwrError::new(
                                kind,
                                "write rejected as automated behavior (X code 226): X flagged this write as automation. If this session uses env-only auth (auth_token+ct0 pair, no full cookie string), re-login with full browser cookies (Method B) or a fresh full-cookie paste — otherwise the ACCOUNT itself is flagged: back off for hours, test further writes on a throwaway account, and check `twr user-posts` before retrying to avoid a double-post",
                            )
                        } else {
                            twr_core::TwrError::new(
                                kind,
                                format!("write rejected (X code {code}): {message}"),
                            )
                        };
                        mark_prepared(&store_path, idempotency_key.as_deref(), now);
                        return (
                            serde_json::json!({"error": err.message, "outcome": "rejected"}),
                            kind.exit_code(),
                        );
                    }
                }
                Ok(())
            }
            Err(_) => Err((format!("{cmd} failed: transport error"), 5, true)),
        }
    };
    let u01 = (now % 1000) as f64 / 1000.0;
    tokio::time::sleep(std::time::Duration::from_secs_f64(
        cli::write::write_delay_secs(u01),
    ))
    .await;
    if let Err((message, code, ambiguous)) = outcome {
        // Definite server rejection → back to `prepared` (retryable);
        // transport-level failure after `sent` → `unknown` (never
        // auto-retry — the write may have landed) (bead sxu).
        if ambiguous {
            mark_unknown(&store_path, idempotency_key.as_deref());
        } else {
            mark_prepared(&store_path, idempotency_key.as_deref(), now);
        }
        return (
            serde_json::json!({
                "error": message,
                "outcome": if ambiguous { "unknown" } else { "rejected" },
            }),
            code,
        );
    }
    // Budgets were RESERVED at send time (bead nku) — no double count.
    if let Err(e) = idem_set(
        &store_path,
        idempotency_key.as_deref(),
        twr_core::WriteState::Acknowledged,
        Some(serde_json::json!({"ok": true, "operation": cmd})),
        now,
    ) {
        eprintln!("twr: write landed but idempotency ack failed: {e}");
    }
    (
        serde_json::json!({"ok": true, "operation": cmd, "target": target_id}),
        0,
    )
}

/// Arguments for one list-management write. Operation strings are the
/// lowercase CLI subcommand names (the policy-whitelist convention) —
/// NOT the GraphQL op names.
enum ListWriteArgs {
    Create {
        name: String,
        description: Option<String>,
        private: bool,
        idempotency_key: Option<String>,
    },
    Edit {
        id: String,
        name: String,
        description: String,
        private: bool,
        idempotency_key: Option<String>,
    },
    Delete {
        id: String,
        idempotency_key: Option<String>,
    },
    AddMember {
        list_id: String,
        user_id: String,
        idempotency_key: Option<String>,
    },
    RemoveMember {
        list_id: String,
        user_id: String,
        idempotency_key: Option<String>,
    },
    Follow {
        id: String,
        idempotency_key: Option<String>,
    },
    Unfollow {
        id: String,
        idempotency_key: Option<String>,
    },
    Pin {
        id: String,
        idempotency_key: Option<String>,
    },
    Unpin {
        id: String,
        idempotency_key: Option<String>,
    },
}

impl ListWriteArgs {
    /// CLI operation string (policy whitelist + envelopes).
    fn operation(&self) -> &'static str {
        match self {
            ListWriteArgs::Create { .. } => "list-create",
            ListWriteArgs::Edit { .. } => "list-edit",
            ListWriteArgs::Delete { .. } => "list-delete",
            ListWriteArgs::AddMember { .. } => "list-add-member",
            ListWriteArgs::RemoveMember { .. } => "list-remove-member",
            ListWriteArgs::Follow { .. } => "list-follow",
            ListWriteArgs::Unfollow { .. } => "list-unfollow",
            ListWriteArgs::Pin { .. } => "list-pin",
            ListWriteArgs::Unpin { .. } => "list-unpin",
        }
    }

    /// GraphQL operation + variables for the mutation.
    fn graphql(&self) -> (&'static str, serde_json::Value) {
        match self {
            ListWriteArgs::Create {
                name,
                description,
                private,
                ..
            } => (
                "CreateList",
                cli::write::create_list_vars(name, description.as_deref(), *private),
            ),
            ListWriteArgs::Edit {
                id,
                name,
                description,
                private,
                ..
            } => (
                "UpdateList",
                cli::write::update_list_vars(id, Some(name), Some(description), Some(*private)),
            ),
            ListWriteArgs::Delete { id, .. } => ("DeleteList", cli::write::list_id_vars(id)),
            ListWriteArgs::AddMember {
                list_id, user_id, ..
            } => (
                "ListAddMember",
                cli::write::list_member_vars(list_id, user_id),
            ),
            ListWriteArgs::RemoveMember {
                list_id, user_id, ..
            } => (
                "ListRemoveMember",
                cli::write::list_member_vars(list_id, user_id),
            ),
            ListWriteArgs::Follow { id, .. } => ("ListSubscribe", cli::write::list_id_vars(id)),
            ListWriteArgs::Unfollow { id, .. } => ("ListUnsubscribe", cli::write::list_id_vars(id)),
            // No PinList/UnpinList op exists (deck-wide grep) — the sidebar
            // equivalent is UpdatePinnedTimelines with a best-effort
            // `{listId, pinned}` shape, flagged for live confirmation.
            // (UNREACHABLE: run_list_write fails closed for Pin/Unpin
            // before reaching here — UpdatePinnedTimelines item shape is
            // UNCONFIRMED, live-probed 2026-09-20. See bead o1l.3.6.)
            ListWriteArgs::Pin { id, .. } => (
                "UpdatePinnedTimelines",
                serde_json::json!({"listId": id, "pinned": true}),
            ),
            ListWriteArgs::Unpin { id, .. } => (
                "UpdatePinnedTimelines",
                serde_json::json!({"listId": id, "pinned": false}),
            ),
        }
    }

    fn idempotency_key(&self) -> Option<String> {
        match self {
            ListWriteArgs::Create {
                idempotency_key, ..
            }
            | ListWriteArgs::Edit {
                idempotency_key, ..
            }
            | ListWriteArgs::Delete {
                idempotency_key, ..
            }
            | ListWriteArgs::AddMember {
                idempotency_key, ..
            }
            | ListWriteArgs::RemoveMember {
                idempotency_key, ..
            }
            | ListWriteArgs::Follow {
                idempotency_key, ..
            }
            | ListWriteArgs::Unfollow {
                idempotency_key, ..
            }
            | ListWriteArgs::Pin {
                idempotency_key, ..
            }
            | ListWriteArgs::Unpin {
                idempotency_key, ..
            } => idempotency_key.clone(),
        }
    }

    /// Human target for prompts/previews.
    fn target(&self) -> String {
        match self {
            ListWriteArgs::Create { name, .. } => format!("new list {name:?}"),
            ListWriteArgs::Edit { id, .. } => format!("list {id}"),
            ListWriteArgs::Delete { id, .. } => format!("list {id}"),
            ListWriteArgs::AddMember {
                list_id, user_id, ..
            } => {
                format!("add user {user_id} to list {list_id}")
            }
            ListWriteArgs::RemoveMember {
                list_id, user_id, ..
            } => {
                format!("remove user {user_id} from list {list_id}")
            }
            ListWriteArgs::Follow { id, .. }
            | ListWriteArgs::Unfollow { id, .. }
            | ListWriteArgs::Pin { id, .. }
            | ListWriteArgs::Unpin { id, .. } => format!("list {id}"),
        }
    }
}

/// List-management writes (P6.3): same safety contract as every other write
/// (budget → policy → gate → idempotency → transport → delay → record),
/// GraphQL POST with the deck-confirmed op + vars. Differences from
/// `run_engage`:
/// - create surfaces the new `list_id` (parsed from `data.create_list` /
///   `data.list` / `ListByRestId`-shaped payloads); edit/delete/add/remove/
///   follow/unfollow/pin/unpin return `{ok, operation, target}`.
/// - delete ALWAYS previews first even with `--apply` (like tweet delete),
///   and a delete-retry on an already-deleted list is a success (exit 0),
///   not a failure — not-found is not a failure state for a delete retry
///   (plan §5.5).
/// - add-member/remove-member are idempotent no-ops on duplicate calls
///   (server-confirmed or already-there → success, never an error).
async fn run_list_write(
    opts: &OutputOptions,
    config: &twr_config::TwrConfig,
    args: ListWriteArgs,
) -> (serde_json::Value, i32) {
    use twr_core::{cancelled_data, dry_run_data, Decision};
    let operation = args.operation();
    // Fail CLOSED when no state dir exists (bead nku).
    if let Err(e) = require_write_state() {
        return e;
    }
    if let Some(path) = twr_core::budget::default_log_path() {
        let limit = twr_core::budget::effective_budget(|k| std::env::var(k).ok());
        let today = twr_core::budget::today_utc();
        if let twr_core::BudgetCheck::Deny { used, limit } =
            twr_core::budget::check(&path, &today, limit)
        {
            return (
                serde_json::json!({"error": twr_core::budget::denial_suggestion(used, limit), "outcome": "not_sent"}),
                2,
            );
        }
    }
    if !opts.policy.allows(operation) {
        return (
            serde_json::json!({"error": opts.policy.denial(operation), "outcome": "not_sent"}),
            2,
        );
    }
    let stdin_is_tty = std::io::stdin().is_terminal();
    match cli::write::gate(opts.apply, opts.dry_run, opts.no_interactive, stdin_is_tty) {
        Decision::Deny(msg) => {
            return (serde_json::json!({"error": msg, "outcome": "not_sent"}), 2)
        }
        Decision::Preview => return (dry_run_data(operation), 0),
        Decision::Prompt => {
            eprintln!(
                "This will {} \"{}\". Type 'yes' to proceed:",
                operation,
                args.target()
            );
            let mut line = String::new();
            if std::io::stdin().read_line(&mut line).is_err() || line.trim().to_lowercase() != "yes"
            {
                return (cancelled_data(operation), 0);
            }
        }
        Decision::Execute => {}
        Decision::Cancelled => return (cancelled_data(operation), 0),
    }

    // Delete always previews (id + warning) even with --apply (§5.5).
    if matches!(args, ListWriteArgs::Delete { .. }) {
        eprintln!("list-delete preview: {} (irreversible)", args.target());
    }

    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let store_path = twr_core::idempotency::default_store_path();
    let idempotency_key = scoped_idempotency_key(operation, args.idempotency_key());
    // Idempotency claim → `Prepared` (bead sxu); `Sent` is written
    // immediately before the mutation POST below.
    if let Some(key) = &idempotency_key {
        if let Some(p) = &store_path {
            match state_blocking(|| twr_core::idempotency::claim(p, key, now)) {
                Ok(twr_core::PreCheck::ReplayCached(result)) => {
                    return (
                        serde_json::json!({"idempotent_replay": true, "result": result}),
                        0,
                    );
                }
                Ok(twr_core::PreCheck::RefuseUnknown) => {
                    return (
                        serde_json::json!({"state": "unknown", "suggestion": twr_core::UNKNOWN_SUGGESTION}),
                        1,
                    );
                }
                Ok(twr_core::PreCheck::Proceed) => {}
                Err(e) => return (serde_json::json!({"error": e, "outcome": "not_sent"}), 2),
            }
        }
    }

    let auth = match read_auth(opts) {
        Ok(a) => a,
        Err((AuthFail::Envelope(err), code)) => {
            return emit_fail(
                opts,
                err.with_outcome(twr_core::WriteOutcome::NotSent),
                code,
            );
        }
    };
    let transport = match twr_client::WreqTransport::new_chrome() {
        Ok(t) => t,
        Err(e) => {
            return (
                serde_json::json!({"error": format!("transport: {e}"), "outcome": "not_sent"}),
                5,
            )
        }
    };
    // list-pin/unpin: fail closed BEFORE any network (but AFTER the
    // gate, so --dry-run still previews). UpdatePinnedTimelines takes
    // `{pinnedTimelineItems: [...]}` but the item shape is UNCONFIRMED
    // (live-probed 2026-09-20: every guessed shape 422s; only `[]`
    // round-trips). Same policy as long-form reply/quote vars: refuse to
    // guess rather than send a shape known to fail. See bead o1l.3.6.
    if !opts.dry_run
        && matches!(
            args,
            ListWriteArgs::Pin { .. } | ListWriteArgs::Unpin { .. }
        )
    {
        return (
            serde_json::json!({"error": "list-pin/unpin vars are UNCONFIRMED (UpdatePinnedTimelines item shape unknown) — refusing to guess; see bead o1l.3.6"}),
            2,
        );
    }
    let mut ctx = build_ctx(opts, config, &transport, &auth);
    let (op, vars) = args.graphql();
    let qid = ctx.query_id(op).map(|r| r.query_id).unwrap_or_default();
    let url = format!("https://x.com/i/api/graphql/{qid}/{op}");
    let headers = twr_client::build_headers(&twr_client::HeaderInput {
        creds: &ctx.creds,
        method: "POST",
        os: twr_client::Os::current(),
        chrome_major: &ctx.chrome_major,
        user_agent: ctx.user_agent.as_deref(),
        locale: &ctx.locale,
        transaction_id: None,
    });
    let mut headers = headers;
    // Rettiwt sends a list-context Referer per mutation (create:
    // `https://x.com/i/lists/create`; update/delete:
    // `https://x.com/i/lists/<id>/info`). 214 root cause still UNRESOLVED —
    // this is variable #2 after the in-body queryId below; DevTools capture
    // of x.com/i/lists/create is the ground truth if this also fails.
    twr_client::set_header(
        &mut headers,
        "Referer",
        "https://x.com/i/lists/create".into(),
    );
    let refs: Vec<(&str, &str)> = headers
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    let mut body = serde_json::Map::new();
    body.insert("variables".into(), vars);
    body.insert(
        "features".into(),
        serde_json::Value::Object(twr_graphql::compact_features(op)),
    );
    // Body holds variables+features ONLY (queryId lives in the URL path
    // alone, like every other twr mutation). The in-body `queryId` came
    // from Rettiwt's shape, but live-probing 2026-09-20 proved it is the
    // 214 trigger: identical vars+features succeed via curl without it and
    // 214 WITH it. twikit's own `gql_post` only adds queryId-in-body when
    // features is None — never for list mutations.
    let raw = serde_json::to_vec(&body).unwrap_or_default();
    // Ban-risk throttle (bead o1l.6): per-op token bucket from
    // endpoints.yaml rps/burst — best-effort wait, never fatal.
    cli::exec::throttle_wait(&mut ctx.throttle, op).await;
    // `Sent` immediately before the wire + atomic budget reserve (beads
    // sxu/nku). List ops are not post-family → general budget only.
    // FAIL CLOSED on persistence error (bead 11c).
    if let Err(e) = idem_set(
        &store_path,
        idempotency_key.as_deref(),
        twr_core::WriteState::Sent,
        None,
        now,
    ) {
        return (
            serde_json::json!({"error": format!("could not persist idempotency state; refusing to send: {e}"), "outcome": "not_sent"}),
            5,
        );
    }
    if let Err(e) = reserve_budgets_at_send(false) {
        mark_prepared(&store_path, idempotency_key.as_deref(), now);
        return e;
    }
    let resp = match ctx.transport.post_json(&url, &refs, &raw).await {
        Ok(r) => r,
        Err(_) => {
            mark_unknown(&store_path, idempotency_key.as_deref());
            return (
                serde_json::json!({"state": "unknown", "suggestion": twr_core::UNKNOWN_SUGGESTION}),
                1,
            );
        }
    };
    if resp.status == 429 {
        mark_prepared(&store_path, idempotency_key.as_deref(), now);
        return (
            serde_json::json!({"error": "rate limited", "outcome": "rejected"}),
            4,
        );
    }
    // Delete-retry on an already-deleted list: X answers with a not-found
    // BODY shape — that is SUCCESS for a delete retry (plan §5.5), not a
    // failure. A bare transport 404 is NOT enough: a stale query id also
    // 404s before the mutation runs, and must surface as contract drift,
    // not a false "already deleted".
    if matches!(args, ListWriteArgs::Delete { .. }) && is_not_found_payload(&resp.body) {
        finish_list_write(&store_path, &idempotency_key, now, operation, &args);
        return (
            serde_json::json!({"ok": true, "operation": operation, "target": args.target(), "note": "already deleted"}),
            0,
        );
    }
    if !(200..300).contains(&resp.status) {
        mark_http_write_result(&store_path, idempotency_key.as_deref(), now, resp.status);
        return (
            serde_json::json!({"error": format!("{operation} failed: HTTP {}", resp.status), "outcome": write_http_outcome(resp.status)}),
            twr_core::ErrorKind::from_http_status(resp.status).exit_code(),
        );
    }
    let payload: serde_json::Value = serde_json::from_slice(&resp.body).unwrap_or_default();
    if let Some(errors) = payload.get("errors").and_then(|e| e.as_array()) {
        if let Some(first) = errors.first() {
            // Add/remove-member duplicates are idempotent no-ops, not
            // errors (acceptance o1l.3.4) — detect by message since X has
            // no stable code for "already a member".
            let message = first
                .get("message")
                .and_then(|m| m.as_str())
                .unwrap_or("mutation rejected");
            if matches!(
                args,
                ListWriteArgs::AddMember { .. } | ListWriteArgs::RemoveMember { .. }
            ) && is_already_member_message(message)
            {
                finish_list_write(&store_path, &idempotency_key, now, operation, &args);
                return (
                    serde_json::json!({"ok": true, "operation": operation, "target": args.target(), "note": "already in that state"}),
                    0,
                );
            }
            let code = first.get("code").and_then(|c| c.as_i64()).unwrap_or(-1);
            // Partial-data tolerance (live-found 2026-09-20): X can return
            // HTTP 200 with BOTH `data` (mutation fully applied — e.g.
            // CreateList returns the new list with id_str) AND an `errors[]`
            // entry for a NON-mutation sub-selection (path
            // `list.default_banner_media_results.result`, code 214 — a
            // banner-media decode hiccup server-side, nothing to do with
            // our variables). Failing hard here turned real successes into
            // fake failures (and any retry into a duplicate). When the
            // mutation demonstrably landed (created id present) and the
            // error path points away from the mutation root, report success
            // with the server warning attached — never a fake failure.
            if extract_created_list_id(&payload).is_some() && is_sub_selection_error(first) {
                let message = first
                    .get("message")
                    .and_then(|m| m.as_str())
                    .unwrap_or("mutation rejected");
                if let Some(list_id) = extract_created_list_id(&payload) {
                    finish_list_write(&store_path, &idempotency_key, now, operation, &args);
                    return (
                        serde_json::json!({"ok": true, "operation": operation, "list_id": list_id, "warning": format!("X returned a non-fatal sub-selection warning (code {code}): {message}")}),
                        0,
                    );
                }
            }
            let kind = twr_core::ErrorKind::from_api_code(code);
            let err =
                twr_core::TwrError::new(kind, format!("write rejected (X code {code}): {message}"));
            mark_prepared(&store_path, idempotency_key.as_deref(), now);
            return (
                serde_json::json!({"error": err.message, "outcome": "rejected"}),
                kind.exit_code(),
            );
        }
    }
    // Create surfaces the new list_id for scripting (acceptance o1l.3.1):
    // try create_list/list/ListByRestId shapes, then rest_id/id_str.
    if matches!(args, ListWriteArgs::Create { .. }) {
        if let Some(list_id) = extract_created_list_id(&payload) {
            finish_list_write(&store_path, &idempotency_key, now, operation, &args);
            return (
                serde_json::json!({"ok": true, "operation": operation, "list_id": list_id}),
                0,
            );
        }
        // Accepted but id-less: honest success-without-id (same rule as
        // post's shape-3 bare success — never a fake failure an agent
        // would retry into a duplicate list).
        finish_list_write(&store_path, &idempotency_key, now, operation, &args);
        return (
            serde_json::json!({"ok": true, "operation": operation, "list_id": serde_json::Value::Null, "note": "X accepted the create but returned no id; confirm via `twr lists` before retrying"}),
            0,
        );
    }
    let u01 = (now % 1000) as f64 / 1000.0;
    tokio::time::sleep(std::time::Duration::from_secs_f64(
        cli::write::write_delay_secs(u01),
    ))
    .await;
    finish_list_write(&store_path, &idempotency_key, now, operation, &args);
    (
        serde_json::json!({"ok": true, "operation": operation, "target": args.target()}),
        0,
    )
}

/// Acknowledge a successful list write (bead sxu/nku): budget was
/// RESERVED at send time; this only settles the idempotency key under
/// the state lock.
fn finish_list_write(
    store_path: &Option<std::path::PathBuf>,
    idempotency_key: &Option<String>,
    now: u64,
    operation: &str,
    args: &ListWriteArgs,
) {
    if let Err(e) = idem_set(
        store_path,
        idempotency_key.as_deref(),
        twr_core::WriteState::Acknowledged,
        Some(serde_json::json!({"ok": true, "operation": operation, "target": args.target()})),
        now,
    ) {
        eprintln!("twr: list write landed but idempotency ack failed: {e}");
    }
}

/// True when a response body carries a not-found shape (tombstone /
/// *Unavailable / "not found" message) — for the delete-retry success rule.
fn is_not_found_payload(body: &[u8]) -> bool {
    let payload: serde_json::Value = serde_json::from_slice(body).unwrap_or_default();
    value_mentions_not_found(&payload)
}

/// Walk `message`/`__typename` string fields looking for not-found
/// phrasing (bead c83): the old code serialized the WHOLE body to a
/// lowercase String — a full-tree alloc + scan per list-delete response.
/// Restricting to the two fields X actually uses for this keeps coverage
/// (`errors[].message`, `__typename` tombstones) without the big alloc.
fn value_mentions_not_found(v: &serde_json::Value) -> bool {
    const NEEDLES: [&str; 4] = ["not found", "does not exist", "unavailable", "tombstone"];
    fn hit(s: &str) -> bool {
        let l = s.to_lowercase();
        NEEDLES.iter().any(|n| l.contains(n))
    }
    match v {
        serde_json::Value::Object(map) => map.iter().any(|(k, val)| {
            ((k == "message" || k == "__typename") && val.as_str().is_some_and(hit))
                || value_mentions_not_found(val)
        }),
        serde_json::Value::Array(items) => items.iter().any(value_mentions_not_found),
        _ => false,
    }
}

/// True when a mutation rejection message means "already in that state"
/// (duplicate add / redundant remove) — an idempotent no-op success.
fn is_already_member_message(message: &str) -> bool {
    let m = message.to_lowercase();
    m.contains("already")
        || m.contains("is already a member")
        || m.contains("not a member")
        || m.contains("not in the list")
}

/// Extract a created list id from the known response shapes:
/// `data.create_list(.list)`, bare `data.list`, or `rest_id`/`id_str`
/// at any of those levels.
fn extract_created_list_id(payload: &serde_json::Value) -> Option<String> {
    for pointer in [
        "/data/create_list/list/id_str",
        "/data/create_list/id_str",
        "/data/create_list/list/rest_id",
        "/data/list/id_str",
        "/data/list/rest_id",
        "/data/create_list/list/id",
        "/data/list/id",
    ] {
        if let Some(id) = payload
            .pointer(pointer)
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
        {
            return Some(id.to_string());
        }
    }
    None
}

/// True when a GraphQL error targets a sub-selection (nested field) rather
/// than the mutation root — i.e., its `path` descends more than one level
/// below the operation root. Used by the partial-data success rule: when
/// the mutation landed (id present) but only a non-critical sub-field
/// errored (e.g. banner media, code 214), report success with a warning
/// instead of a fake failure.
fn is_sub_selection_error(error: &serde_json::Value) -> bool {
    let Some(path) = error.get("path") else {
        return false;
    };
    let Some(path_arr) = path.as_array() else {
        return false;
    };
    // A root-level error has a single-segment path (the mutation's own
    // return field). Multi-segment paths descend into sub-selections.
    path_arr.len() > 1
}

// ── DM (P6.5, highest-scrutiny surface — see SKILL.md §6) ────────────────

/// `twr dm-list`: 1.1 REST inbox (`dm/inbox_initial_state.json` first page,
/// `dm/inbox_timeline/trusted.json` when paging) — Rettiwt-API
/// `DMRequests.inboxInitial/inboxTimeline` VERBATIM shape
/// (cdn.jsdelivr.net/npm/rettiwt-api@7.1.3/src/requests/DirectMessage.ts,
/// fetched 2026-09-16; conv id example "394028042-1712730991884689408"
/// confirms the partner-self format twikit's send_dm builds).
/// PARAM GAP (documented, not fixed blind): Rettiwt sends a ~30-key
/// BaseDMParams+DMUserIncludeParams bundle (nsfw_filtering, cards_platform,
/// tweet_mode=extended, include_groups, supports_reactions, ext=mediaColor…,
/// dm_users=true on initial / false on timeline, …); we send only
/// dm_users (+max_id when paging). Tolerant parsers make this a fidelity
/// gap, not a correctness bug — dm-list already returns HTTP 200 live.
/// If a future live call returns thin/wrong payloads, align params toward
/// Rettiwt's bundle before suspecting anything else.
///
/// NO GraphQL op exists for DM inbox — do not add one. Envelope
/// UNCONFIRMED against a live capture — tolerant parsing.
async fn run_dm_list(opts: &OutputOptions, cursor: Option<String>) -> (serde_json::Value, i32) {
    let auth = match read_auth(opts) {
        Ok(a) => a,
        Err((AuthFail::Envelope(err), code)) => {
            return emit_fail(opts, err, code);
        }
    };
    let transport = match twr_client::WreqTransport::new_chrome() {
        Ok(t) => t,
        Err(e) => return (serde_json::json!({"error": format!("transport: {e}")}), 5),
    };
    let config = twr_config::TwrConfig::default();
    let mut ctx = build_ctx(opts, &config, &transport, &auth);
    // Ban-risk throttle (bead o1l.6): DM reads share the gentle read-class
    // bucket (0.5/2), same as Notifications/Mentions.
    cli::exec::throttle_wait(&mut ctx.throttle, "DmList").await;
    let url = match &cursor {
        Some(c) => format!(
            "https://x.com/i/api/1.1/dm/inbox_timeline/trusted.json?max_id={}&dm_users=false",
            twr_client::url_encode_query(c)
        ),
        None => "https://x.com/i/api/1.1/dm/inbox_initial_state.json?dm_users=true".to_string(),
    };
    let headers = twr_client::build_headers(&twr_client::HeaderInput {
        creds: &ctx.creds,
        method: "GET",
        os: twr_client::Os::current(),
        chrome_major: &ctx.chrome_major,
        user_agent: ctx.user_agent.as_deref(),
        locale: &ctx.locale,
        transaction_id: None,
    });
    let refs: Vec<(&str, &str)> = headers
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    let resp = match ctx.transport.get(&url, &refs).await {
        Ok(r) => r,
        Err(_) => return (serde_json::json!({"error": "dm-list fetch failed"}), 5),
    };
    if resp.status == 429 {
        return (serde_json::json!({"error": "rate limited"}), 4);
    }
    if resp.status == 404 {
        return (
            serde_json::json!({"error": "contract drift (DM inbox endpoint moved)"}),
            6,
        );
    }
    // Any other non-2xx is an error, never an empty success (k8h).
    if !(200..300).contains(&resp.status) {
        let kind = twr_core::ErrorKind::from_http_status(resp.status);
        return (
            serde_json::json!({"error": format!("dm-list fetch failed: HTTP {}", resp.status)}),
            kind.exit_code(),
        );
    }
    let body: serde_json::Value = serde_json::from_slice(&resp.body).unwrap_or_default();
    let (convs, next) = twr_model::parse_dm_inbox_response(&body);
    let mut page = serde_json::json!({"returned": convs.len(), "hasMore": next.is_some()});
    if let Some(c) = next {
        page["nextCursor"] = serde_json::json!(c);
    }
    (serde_json::json!({"conversations": convs, "page": page}), 0)
}

/// `twr dm-read <conversation_id>`: 1.1 REST `dm/conversation/<id>.json`
/// — Rettiwt-API `DMRequests.conversation` VERBATIM shape (same file as
/// dm-list: `context` = FETCH_DM_CONVERSATION, or _HISTORY when max_id is
/// set; `dm_users=false&include_conversation_info=true`). `--cursor` here is
/// the WITHIN-conversation axis (last message id), a DIFFERENT cursor from
/// dm-list's inbox axis — do not conflate the two (bead o1l.5.2's explicit
/// warning). SAME PARAM GAP as dm-list: we send 3 keys, Rettiwt sends ~30.
/// DM content is user-private: never logged beyond what a Tweet's text
/// already is (no -v/-vv path touches message text here).
async fn run_dm_read(
    opts: &OutputOptions,
    conversation_id: String,
    cursor: Option<String>,
) -> (serde_json::Value, i32) {
    let auth = match read_auth(opts) {
        Ok(a) => a,
        Err((AuthFail::Envelope(err), code)) => {
            return emit_fail(opts, err, code);
        }
    };
    let transport = match twr_client::WreqTransport::new_chrome() {
        Ok(t) => t,
        Err(e) => return (serde_json::json!({"error": format!("transport: {e}")}), 5),
    };
    let config = twr_config::TwrConfig::default();
    let mut ctx = build_ctx(opts, &config, &transport, &auth);
    // Ban-risk throttle (bead o1l.6): same gentle read-class bucket as DmList.
    cli::exec::throttle_wait(&mut ctx.throttle, "DmRead").await;
    let context = if cursor.is_some() {
        "FETCH_DM_CONVERSATION_HISTORY"
    } else {
        "FETCH_DM_CONVERSATION"
    };
    let mut url = format!(
        "https://x.com/i/api/1.1/dm/conversation/{}.json?context={}&dm_users=false&include_conversation_info=true",
        twr_client::url_encode_query(&conversation_id),
        context
    );
    if let Some(c) = &cursor {
        url.push_str(&format!("&max_id={}", twr_client::url_encode_query(c)));
    }
    let headers = twr_client::build_headers(&twr_client::HeaderInput {
        creds: &ctx.creds,
        method: "GET",
        os: twr_client::Os::current(),
        chrome_major: &ctx.chrome_major,
        user_agent: ctx.user_agent.as_deref(),
        locale: &ctx.locale,
        transaction_id: None,
    });
    let refs: Vec<(&str, &str)> = headers
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    let resp = match ctx.transport.get(&url, &refs).await {
        Ok(r) => r,
        Err(_) => return (serde_json::json!({"error": "dm-read fetch failed"}), 5),
    };
    if resp.status == 429 {
        return (serde_json::json!({"error": "rate limited"}), 4);
    }
    if resp.status == 404 {
        return (serde_json::json!({"error": "conversation not found"}), 3);
    }
    // Any other non-2xx is an error, never an empty success (k8h).
    if !(200..300).contains(&resp.status) {
        let kind = twr_core::ErrorKind::from_http_status(resp.status);
        return (
            serde_json::json!({"error": format!("dm-read fetch failed: HTTP {}", resp.status)}),
            kind.exit_code(),
        );
    }
    let body: serde_json::Value = serde_json::from_slice(&resp.body).unwrap_or_default();
    let (msgs, next) = twr_model::parse_dm_conversation_response(&body);
    let mut page = serde_json::json!({"returned": msgs.len(), "hasMore": next.is_some()});
    if let Some(c) = next {
        page["nextCursor"] = serde_json::json!(c);
    }
    (
        serde_json::json!({"conversation_id": conversation_id, "messages": msgs, "page": page}),
        0,
    )
}

/// `twr dm-send <user_id> <text>`: THE highest-scrutiny write in twr — see
/// SKILL.md §6 before touching this. Enforces, in this exact order:
/// 1. own daily cap (`TWR_DM_DAILY_BUDGET`, default 10) — SEPARATE from
///    the general mutation budget (o1l.6 acceptance: a user with general
///    budget left must NOT also get unbounded DMs).
/// 2. `--policy write` EXPLICITLY — "dm-send" is deliberately absent from
///    `Policy::Engagement`'s whitelist (that omission IS the enforcement;
///    see crates/twr-core/src/policy.rs). Engagement already permits
///    like/retweet/follow/bookmark; DM's spam profile has nothing in
///    common with those four, so it must NOT ride along.
/// 3. the standard --apply/--dry-run/--no-interactive decision table.
/// 4. idempotency (pre_check/Acknowledged, same mechanism as post).
///
/// Wire shape: 1.1 REST `dm/new2.json` POST.
///
/// Source triangulation 2026-09-16 (a3, static-only, bead o1l.5.3 stays
/// OPEN until a solicited live send proves the wire):
///
/// - twikit `v11.dm_new(conversation_id, text, ...)` VERBATIM
///   (raw.githubusercontent.com/d60/twikit/main/twikit/client/v11.py:434-453):
///   body = {cards_platform: "Web-12", conversation_id, dm_users: false,
///   include_cards: 1, include_quote_count: true, recipient_ids: false,
///   text} (+ media_id/reply_to_dm_id when set). Conversation id for a
///   1:1 DM = f"{partner_id}-{self_id}" (twikit/client/client.py:send_dm).
/// - Rettiwt-API DirectMessage + LukewarmIntro snippet use the older shape
///   {recipient_ids, text, ...} WITHOUT conversation_id.
///
/// Our body below keeps {recipient_ids: user_id} and ADDS conversation_id.
/// conversation_id here needs the SELF id (partner-self); we do not know it
/// at this layer, so we send "" and let X resolve by recipient.
///
/// PROBE ORDER if live rejects (reviewer 12's catch: "" vs omitted are
/// different hypotheses — strict validation may hate an empty string more
/// than a missing key, so the two probes discriminate):
/// probe 1 = current superset (conversation_id:"" present);
/// probe 2 = OMIT the key entirely (recipient_ids-only, the pre-triangulation
/// shape). If probe 1 rejects but probe 2 passes, "" was the poison.
/// If BOTH reject, the fix is resolving self id first (verify_credentials
/// chain, like `twr lists` does) and sending "{user_id}-{self_id}".
///
/// NO batch flag, one recipient per call, by design — never add one
/// (SKILL.md §6).
async fn run_dm_send(
    opts: &OutputOptions,
    user_id: String,
    text: String,
    idempotency_key: Option<String>,
) -> (serde_json::Value, i32) {
    let idempotency_key = scoped_idempotency_key("dm-send", idempotency_key);
    use twr_core::{cancelled_data, dry_run_data, Decision};
    // Client-side input validation (bead 0p9): the recipient must be a
    // numeric X user id and the text non-empty — usage errors (exit 2)
    // that fail even on --dry-run, before budgets or the apply gate.
    if user_id.trim().is_empty() || !user_id.trim().chars().all(|c| c.is_ascii_digit()) {
        return (
            serde_json::json!({"error": format!("dm-send recipient must be a numeric user id, got: {user_id}"), "outcome": "not_sent"}),
            2,
        );
    }
    if text.trim().is_empty() {
        return (
            serde_json::json!({"error": "dm-send text is empty or whitespace", "outcome": "not_sent"}),
            2,
        );
    }
    // Fail CLOSED when no state dir exists (bead nku): DM budgets and
    // idempotency cannot be enforced, so refuse before any side effect.
    if let Err(e) = require_write_state() {
        return e;
    }
    // 1. DM's own daily cap — checked BEFORE policy, same "no side effects
    // on denial" ordering as the general budget in run_post_write.
    if let Some(path) = twr_core::budget::default_dm_log_path() {
        let limit = twr_core::budget::effective_dm_budget(|k| std::env::var(k).ok());
        let today = twr_core::budget::today_utc();
        if let twr_core::BudgetCheck::Deny { used, limit } =
            twr_core::budget::check(&path, &today, limit)
        {
            return (
                serde_json::json!({"error": twr_core::budget::dm_denial_suggestion(used, limit), "outcome": "not_sent"}),
                2,
            );
        }
    }
    // 1b. GENERAL mutation budget fast-fail (bead nku): DM send is a
    // mutation like any other — it must count against mutations.json too.
    // The atomic reserve below is authoritative; this is the early-out.
    if let Some(path) = twr_core::budget::default_log_path() {
        let limit = twr_core::budget::effective_budget(|k| std::env::var(k).ok());
        let today = twr_core::budget::today_utc();
        if let twr_core::BudgetCheck::Deny { used, limit } =
            twr_core::budget::check(&path, &today, limit)
        {
            return (
                serde_json::json!({"error": twr_core::budget::denial_suggestion(used, limit), "outcome": "not_sent"}),
                2,
            );
        }
    }
    // 2. Policy: "dm-send" is not in the Engagement whitelist, so only
    // Policy::Write allows it — read_only AND engagement both deny.
    if !opts.policy.allows("dm-send") {
        return (
            serde_json::json!({"error": opts.policy.denial("dm-send"), "outcome": "not_sent"}),
            2,
        );
    }
    let stdin_is_tty = std::io::stdin().is_terminal();
    match cli::write::gate(opts.apply, opts.dry_run, opts.no_interactive, stdin_is_tty) {
        Decision::Deny(msg) => {
            return (serde_json::json!({"error": msg, "outcome": "not_sent"}), 2)
        }
        Decision::Preview => return (dry_run_data("dm-send"), 0),
        Decision::Prompt => {
            if opts.no_interactive {
                return (
                    serde_json::json!({"error": "needs --apply or --dry-run", "outcome": "not_sent"}),
                    2,
                );
            }
            eprintln!("This will dm-send to user {user_id}. Type 'yes' to proceed:");
            let mut line = String::new();
            if std::io::stdin().read_line(&mut line).is_err() || line.trim().to_lowercase() != "yes"
            {
                return (cancelled_data("dm-send"), 0);
            }
        }
        Decision::Execute => {}
        Decision::Cancelled => return (cancelled_data("dm-send"), 0),
    }

    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let store_path = twr_core::idempotency::default_store_path();
    // Idempotency claim → `Prepared` (bead sxu); `Sent` immediately before
    // the DM POST below.
    if let Some(key) = &idempotency_key {
        if let Some(p) = &store_path {
            match state_blocking(|| twr_core::idempotency::claim(p, key, now)) {
                Ok(twr_core::PreCheck::ReplayCached(result)) => {
                    return (
                        serde_json::json!({"idempotent_replay": true, "result": result}),
                        0,
                    )
                }
                Ok(twr_core::PreCheck::RefuseUnknown) => {
                    return (
                        serde_json::json!({"state": "unknown", "suggestion": twr_core::UNKNOWN_SUGGESTION}),
                        1,
                    )
                }
                Ok(twr_core::PreCheck::Proceed) => {}
                Err(e) => return (serde_json::json!({"error": e, "outcome": "not_sent"}), 2),
            }
        }
    }

    let auth = match read_auth(opts) {
        Ok(a) => a,
        Err((AuthFail::Envelope(err), code)) => {
            return emit_fail(
                opts,
                err.with_outcome(twr_core::WriteOutcome::NotSent),
                code,
            );
        }
    };
    let transport = match twr_client::WreqTransport::new_chrome() {
        Ok(t) => t,
        Err(e) => {
            return (
                serde_json::json!({"error": format!("transport: {e}"), "outcome": "not_sent"}),
                5,
            )
        }
    };
    let config = twr_config::TwrConfig::default();
    let mut ctx = build_ctx(opts, &config, &transport, &auth);
    let url = "https://x.com/i/api/1.1/dm/new2.json";
    let headers = twr_client::build_headers(&twr_client::HeaderInput {
        creds: &ctx.creds,
        method: "POST",
        os: twr_client::Os::current(),
        chrome_major: &ctx.chrome_major,
        user_agent: ctx.user_agent.as_deref(),
        locale: &ctx.locale,
        transaction_id: None,
    });
    let mut refs: Vec<(&str, &str)> = headers
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    refs.push(("Content-Type", "application/json"));
    let body = serde_json::json!({
        "recipient_ids": user_id,
        "conversation_id": "",
        "text": text,
        "cards_platform": "Web-12",
        "include_cards": 1,
        "include_quote_count": true,
        "dm_users": false,
    });
    let raw = serde_json::to_vec(&body).unwrap_or_default();
    // Ban-risk throttle (bead o1l.6): strictest mutation bucket (0.3/1) —
    // DMs are the highest-scrutiny surface (SKILL.md §6).
    cli::exec::throttle_wait(&mut ctx.throttle, "DmSend").await;
    // `Sent` immediately before the wire (bead sxu) + atomic reserves for
    // BOTH the general mutation budget and DM's own daily cap (bead nku —
    // DM send previously skipped the general budget entirely).
    // FAIL CLOSED on persistence error (bead 11c).
    if let Err(e) = idem_set(
        &store_path,
        idempotency_key.as_deref(),
        twr_core::WriteState::Sent,
        None,
        now,
    ) {
        return (
            serde_json::json!({"error": format!("could not persist idempotency state; refusing to send: {e}"), "outcome": "not_sent"}),
            5,
        );
    }
    if let Err(e) = reserve_budgets_at_send(false) {
        mark_prepared(&store_path, idempotency_key.as_deref(), now);
        return e;
    }
    {
        let today = twr_core::budget::today_utc();
        if let Some(path) = twr_core::budget::default_dm_log_path() {
            let limit = twr_core::budget::effective_dm_budget(|k| std::env::var(k).ok());
            match state_blocking(|| twr_core::budget::reserve(&path, &today, limit)) {
                Ok(twr_core::BudgetCheck::Allow { .. }) => {}
                Ok(twr_core::BudgetCheck::Deny { used, limit }) => {
                    mark_prepared(&store_path, idempotency_key.as_deref(), now);
                    return (
                        serde_json::json!({"error": twr_core::budget::dm_denial_suggestion(used, limit), "outcome": "not_sent"}),
                        2,
                    );
                }
                Err(e) => {
                    mark_prepared(&store_path, idempotency_key.as_deref(), now);
                    return (serde_json::json!({"error": e, "outcome": "not_sent"}), 2);
                }
            }
        }
    }
    let resp = match ctx.transport.post_json(url, &refs, &raw).await {
        Ok(r) => r,
        Err(_) => {
            mark_unknown(&store_path, idempotency_key.as_deref());
            return (
                serde_json::json!({"state": "unknown", "suggestion": twr_core::UNKNOWN_SUGGESTION}),
                1,
            );
        }
    };
    if resp.status == 429 {
        mark_prepared(&store_path, idempotency_key.as_deref(), now);
        return (
            serde_json::json!({"error": "rate limited", "outcome": "rejected"}),
            4,
        );
    }
    if !(200..300).contains(&resp.status) {
        mark_http_write_result(&store_path, idempotency_key.as_deref(), now, resp.status);
        return (
            serde_json::json!({"error": format!("dm-send failed: HTTP {}", resp.status), "outcome": write_http_outcome(resp.status)}),
            twr_core::ErrorKind::from_http_status(resp.status).exit_code(),
        );
    }
    let payload: serde_json::Value = serde_json::from_slice(&resp.body).unwrap_or_default();
    if let Some(errors) = payload.get("errors").and_then(|e| e.as_array()) {
        if let Some(first) = errors.first() {
            let code = first.get("code").and_then(|c| c.as_i64()).unwrap_or(-1);
            let message = first
                .get("message")
                .and_then(|m| m.as_str())
                .unwrap_or("mutation rejected");
            let kind = twr_core::ErrorKind::from_api_code(code);
            let err = twr_core::TwrError::new(
                kind,
                format!("dm-send rejected (X code {code}): {message}"),
            );
            mark_prepared(&store_path, idempotency_key.as_deref(), now);
            return (
                serde_json::json!({"error": err.message, "outcome": "rejected"}),
                kind.exit_code(),
            );
        }
    }
    let u01 = (now % 1000) as f64 / 1000.0;
    tokio::time::sleep(std::time::Duration::from_secs_f64(
        cli::write::write_delay_secs(u01),
    ))
    .await;
    // Budgets were RESERVED at send time (bead nku) — no double count.
    if let Err(e) = idem_set(
        &store_path,
        idempotency_key.as_deref(),
        twr_core::WriteState::Acknowledged,
        Some(serde_json::json!({"ok": true, "recipient": user_id})),
        now,
    ) {
        eprintln!("twr: write landed but idempotency ack failed: {e}");
    }
    (
        serde_json::json!({"ok": true, "operation": "dm-send", "recipient": user_id}),
        0,
    )
}

/// `twr impressions`: submit a caller-supplied batch of timeline
/// impression events to X's flow endpoint (issue #20). Opt-in only —
/// reads never emit feedback and twr never fabricates events; the batch
/// comes from `--input <file>` or stdin and is passed through verbatim.
/// Policy: "impressions" is absent from the Engagement whitelist, so only
/// `--policy write` allows it. Accounting: the general mutation budget
/// applies (not the post cap, not the DM cap); local `id`/`event_id`
/// fields dedup against a 7-day seen store so a resubmitted batch cannot
/// double-report.
async fn run_impressions(
    opts: &OutputOptions,
    input: Option<String>,
    idempotency_key: Option<String>,
) -> (serde_json::Value, i32) {
    let idempotency_key = scoped_idempotency_key("impressions", idempotency_key);
    use twr_core::{cancelled_data, dry_run_data, Decision};
    // 1. Read + validate the batch first — local failures are `not_sent`.
    let raw = match input.as_deref() {
        Some("-") | None => {
            if std::io::stdin().is_terminal() {
                return (
                    serde_json::json!({"error": "impressions needs --input <file> or a JSON batch on stdin", "outcome": "not_sent"}),
                    2,
                );
            }
            let mut buf = String::new();
            match std::io::Read::read_to_string(&mut std::io::stdin(), &mut buf) {
                Ok(_) => buf,
                Err(e) => {
                    return (
                        serde_json::json!({"error": format!("cannot read stdin: {e}"), "outcome": "not_sent"}),
                        2,
                    )
                }
            }
        }
        Some(path) => match std::fs::read_to_string(path) {
            Ok(s) => s,
            Err(e) => {
                return (
                    serde_json::json!({"error": format!("cannot read --input {path}: {e}"), "outcome": "not_sent"}),
                    2,
                )
            }
        },
    };
    let events = match cli::impressions::parse_batch(&raw) {
        Ok(e) => e,
        Err(e) => return (serde_json::json!({"error": e, "outcome": "not_sent"}), 2),
    };
    // Fail CLOSED without a state dir (bead nku): budgets + idempotency +
    // the seen store all live there.
    if let Err(e) = require_write_state() {
        return e;
    }
    // General mutation budget fast-fail BEFORE the gate (parity with the
    // other writers — reserve_budgets_at_send stays authoritative).
    if let Some(path) = twr_core::budget::default_log_path() {
        let limit = twr_core::budget::effective_budget(|k| std::env::var(k).ok());
        let today = twr_core::budget::today_utc();
        if let twr_core::BudgetCheck::Deny { used, limit } =
            twr_core::budget::check(&path, &today, limit)
        {
            return (
                serde_json::json!({"error": twr_core::budget::denial_suggestion(used, limit), "outcome": "not_sent"}),
                2,
            );
        }
    }
    // 2. Policy: write-only (see fn doc).
    if !opts.policy.allows("impressions") {
        return (
            serde_json::json!({"error": opts.policy.denial("impressions"), "outcome": "not_sent"}),
            2,
        );
    }
    let stdin_is_tty = std::io::stdin().is_terminal();
    match cli::write::gate(opts.apply, opts.dry_run, opts.no_interactive, stdin_is_tty) {
        Decision::Deny(msg) => {
            return (serde_json::json!({"error": msg, "outcome": "not_sent"}), 2)
        }
        Decision::Preview => {
            let mut d = dry_run_data("impressions");
            d["events"] = serde_json::json!(events.len());
            d["max_batch"] = serde_json::json!(cli::impressions::MAX_BATCH);
            d["endpoint"] = serde_json::json!("flow/timeline.json");
            return (d, 0);
        }
        Decision::Prompt => {
            if opts.no_interactive {
                return (
                    serde_json::json!({"error": "needs --apply or --dry-run", "outcome": "not_sent"}),
                    2,
                );
            }
            eprintln!(
                "This will submit {} impression event(s) to X. Type 'yes' to proceed:",
                events.len()
            );
            let mut line = String::new();
            if std::io::stdin().read_line(&mut line).is_err() || line.trim().to_lowercase() != "yes"
            {
                return (cancelled_data("impressions"), 0);
            }
        }
        Decision::Execute => {}
        Decision::Cancelled => return (cancelled_data("impressions"), 0),
    }
    // 3. Local duplicate suppression (7-day seen store).
    let seen_path = cli::impressions::seen_path();
    let seen: std::collections::HashSet<String> = seen_path
        .as_deref()
        .map(cli::impressions::load_seen)
        .unwrap_or_default()
        .into_keys()
        .collect();
    let (fresh, skipped) = cli::impressions::partition_seen(&events, &seen);
    if fresh.is_empty() {
        return (
            serde_json::json!({"ok": true, "operation": "impressions", "submitted": 0, "skipped_duplicates": skipped, "note": "all events already submitted locally"}),
            0,
        );
    }
    // 4. Idempotency claim → `Prepared` (bead sxu); `Sent` immediately
    //    before the wire. Same crash-safety contract as every write.
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let store_path = twr_core::idempotency::default_store_path();
    if let Some(key) = &idempotency_key {
        if let Some(p) = &store_path {
            match state_blocking(|| twr_core::idempotency::claim(p, key, now)) {
                Ok(twr_core::PreCheck::ReplayCached(result)) => {
                    return (
                        serde_json::json!({"idempotent_replay": true, "result": result}),
                        0,
                    )
                }
                Ok(twr_core::PreCheck::RefuseUnknown) => {
                    return (
                        serde_json::json!({"state": "unknown", "suggestion": twr_core::UNKNOWN_SUGGESTION}),
                        1,
                    )
                }
                Ok(twr_core::PreCheck::Proceed) => {}
                Err(e) => return (serde_json::json!({"error": e, "outcome": "not_sent"}), 2),
            }
        }
    }
    let auth = match read_auth(opts) {
        Ok(a) => a,
        Err((AuthFail::Envelope(err), code)) => {
            return emit_fail(
                opts,
                err.with_outcome(twr_core::WriteOutcome::NotSent),
                code,
            );
        }
    };
    let transport = match twr_client::WreqTransport::new_chrome() {
        Ok(t) => t,
        Err(e) => {
            return (
                serde_json::json!({"error": format!("transport: {e}"), "outcome": "not_sent"}),
                5,
            )
        }
    };
    let config = twr_config::TwrConfig::default();
    let mut ctx = build_ctx(opts, &config, &transport, &auth);
    cli::exec::throttle_wait(&mut ctx.throttle, "Impressions").await;
    // flow/timeline.json is gated behind x-client-transaction-id like the
    // gated GraphQL ops — derive ingredients and mint a per-request id
    // (issue #20: the endpoint 404s without it). Best-effort: a derive
    // failure still sends the request unsigned rather than blocking.
    ctx.ensure_tx_for_request("Impressions").await;
    let tx_id = ctx.tx_id_for("POST", "/i/api/1.1/flow/timeline.json");
    // `Sent` immediately before the wire — FAIL CLOSED on persistence
    // error (bead 11c), same as every other mutation.
    if let Err(e) = idem_set(
        &store_path,
        idempotency_key.as_deref(),
        twr_core::WriteState::Sent,
        None,
        now,
    ) {
        return (
            serde_json::json!({"error": format!("could not persist idempotency state; refusing to send: {e}"), "outcome": "not_sent"}),
            5,
        );
    }
    // General mutation budget only — impressions are telemetry, not
    // content writes, so the post cap and DM cap do not apply.
    if let Err(e) = reserve_budgets_at_send(false) {
        mark_prepared(&store_path, idempotency_key.as_deref(), now);
        return e;
    }
    let headers = twr_client::build_headers(&twr_client::HeaderInput {
        creds: &ctx.creds,
        method: "POST",
        os: twr_client::Os::current(),
        chrome_major: &ctx.chrome_major,
        user_agent: ctx.user_agent.as_deref(),
        locale: &ctx.locale,
        transaction_id: tx_id.as_deref(),
    });
    let mut refs: Vec<(&str, &str)> = headers
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    refs.push(("Content-Type", "application/x-www-form-urlencoded"));
    let resp = match send_impressions_batch(ctx.transport, &refs, &fresh).await {
        Ok(r) => r,
        Err(_) => {
            mark_unknown(&store_path, idempotency_key.as_deref());
            return (
                serde_json::json!({"state": "unknown", "suggestion": twr_core::UNKNOWN_SUGGESTION}),
                1,
            );
        }
    };
    if resp.status == 429 {
        mark_prepared(&store_path, idempotency_key.as_deref(), now);
        return (
            serde_json::json!({"error": "rate limited", "outcome": "rejected"}),
            4,
        );
    }
    if !(200..300).contains(&resp.status) {
        mark_http_write_result(&store_path, idempotency_key.as_deref(), now, resp.status);
        return impressions_http_error(resp.status);
    }
    // Confirmed: record dedup ids, ack idempotency, report counts.
    if let Some(p) = &seen_path {
        cli::impressions::record_seen(p, &cli::impressions::sent_ids(&fresh), now);
    }
    if let Err(e) = idem_set(
        &store_path,
        idempotency_key.as_deref(),
        twr_core::WriteState::Acknowledged,
        Some(serde_json::json!({"submitted": fresh.len()})),
        now,
    ) {
        eprintln!("twr: write landed but idempotency ack failed: {e}");
    }
    (
        serde_json::json!({
            "ok": true,
            "operation": "impressions",
            "submitted": fresh.len(),
            "skipped_duplicates": skipped,
            "endpoint": "flow/timeline.json",
        }),
        0,
    )
}

/// X's flow telemetry endpoint for impression feedback (issue #20).
const IMPRESSIONS_URL: &str = "https://x.com/i/api/1.1/flow/timeline.json";

/// POST one deduplicated impression batch. Extracted for mocked-transport
/// tests: the caller supplies headers (auth + transaction id), this owns
/// only the `debug=true&log=` body shape.
async fn send_impressions_batch(
    transport: &dyn twr_client::HttpTransport,
    refs: &[(&str, &str)],
    events: &[serde_json::Value],
) -> Result<twr_client::TransportResponse, twr_client::TransportError> {
    let body = cli::impressions::form_body(&cli::impressions::log_payload(events));
    transport.post_json(IMPRESSIONS_URL, refs, &body).await
}

/// Non-2xx impressions response → `(data, exit_code)` with the issue #17
/// outcome classification (404 stale gate → not_sent, 5xx → unknown,
/// other → rejected).
fn impressions_http_error(status: u16) -> (serde_json::Value, i32) {
    (
        serde_json::json!({
            "error": format!("impressions failed: HTTP {status}"),
            "outcome": write_http_outcome(status),
        }),
        twr_core::ErrorKind::from_http_status(status).exit_code(),
    )
}

/// `twr completions <shell>`: script to stdout, instructions to stderr
/// (xf split — keeps output pipeable). Not an envelope command.
fn run_completions(shell: &str) -> anyhow::Result<()> {
    use clap_complete::{generate, shells};
    use std::io::stdout;
    let mut cmd = Cli::command();
    match shell.to_lowercase().as_str() {
        "bash" => generate(shells::Bash, &mut cmd, "twr", &mut stdout()),
        "zsh" => generate(shells::Zsh, &mut cmd, "twr", &mut stdout()),
        "fish" => generate(shells::Fish, &mut cmd, "twr", &mut stdout()),
        "powershell" | "power-shell" => {
            generate(shells::PowerShell, &mut cmd, "twr", &mut stdout())
        }
        "elvish" => generate(shells::Elvish, &mut cmd, "twr", &mut stdout()),
        other => {
            eprintln!("unknown shell: {other} (bash|zsh|fish|powershell|elvish)");
            std::process::exit(2);
        }
    }
    eprintln!("install: save stdout to your shell's completion dir (bash: /etc/bash_completion.d/ or ~/.local/share/bash-completion/; zsh: a dir on $fpath then `compinit`; fish: ~/.config/fish/completions/twr.fish)");
    Ok(())
}

/// Human renderer: same structs as JSON, table view (plan §0.1).
fn render_human(kind: &str, data: &serde_json::Value, opts: &OutputOptions) -> String {
    // Deserialize straight from the borrowed Value — `from_value(v.clone())`
    // deep-cloned whole tweet/user subtrees per render (bead c83).
    let tweets: Vec<twr_model::Tweet> = data
        .get("tweets")
        .and_then(|v| <Vec<twr_model::Tweet> as serde::Deserialize>::deserialize(v).ok())
        .unwrap_or_default();
    if !tweets.is_empty() || kind == "tweet_list" {
        let show_score = tweets.iter().any(|t| t.score.is_some());
        return cli::table::tweet_table(&tweets, opts.full_text, opts.time_mode, show_score);
    }
    if kind == "user" {
        if let Ok(u) = <twr_model::UserProfile as serde::Deserialize>::deserialize(data) {
            return cli::table::user_card(&u);
        }
    }
    if kind == "user_list" {
        let users: Vec<twr_model::UserProfile> = data
            .get("users")
            .and_then(|v| <Vec<twr_model::UserProfile> as serde::Deserialize>::deserialize(v).ok())
            .unwrap_or_default();
        // An empty list gets a line, not a bare table: a header over no rows
        // reads like a rendering bug rather than "nothing came back".
        let mut out = if users.is_empty() {
            "no users returned".to_string()
        } else {
            cli::table::user_table(&users)
        };
        // Pagination the JSON envelope carries is worth carrying here too --
        // the cursor is what makes the list continuable.
        if let Some(cursor) = data
            .pointer("/page/nextCursor")
            .and_then(|c| c.as_str())
            .filter(|c| !c.is_empty())
        {
            out.push_str(&format!("\nmore available: --cursor {cursor}"));
        }
        return out;
    }
    if kind == "tweet_detail" || kind == "article" {
        if let Ok(t) = <twr_model::Tweet as serde::Deserialize>::deserialize(data) {
            return cli::table::tweet_table(std::slice::from_ref(&t), true, opts.time_mode, false);
        }
    }
    // Fallback for status/doctor/query-ids/auth: pretty JSON (human-readable).
    serde_json::to_string_pretty(data).unwrap_or_default()
}

/// Set while `twr mcp` serves stdio (bead mew): `emit_fail` must NOT print
/// an envelope to stdout (that channel carries JSON-RPC frames) and must
/// NOT `process::exit` (that would kill the whole MCP server on the first
/// unauthenticated tool call). In this mode it returns the failure as a
/// `(data, code)` tuple so the caller's normal error-envelope path (or
/// `mcp_invoke`) renders `ok:false` instead.
static MCP_SERVE_ACTIVE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Auth-failure path: emit exactly one `ok:false` envelope and exit.
/// Diverges (never returns) so the single-print-owner discipline holds —
/// main's own emit is skipped because we exit here. Under `twr mcp` it
/// returns the tuple instead (see [`MCP_SERVE_ACTIVE`]).
fn emit_fail(opts: &OutputOptions, err: twr_core::TwrError, code: i32) -> (serde_json::Value, i32) {
    if MCP_SERVE_ACTIVE.load(std::sync::atomic::Ordering::Relaxed) {
        return (
            serde_json::json!({
                "error": err.message,
                "error_code": format!("{:?}", err.code),
                "suggestion": err.suggestion,
                "outcome": err.outcome,
            }),
            code,
        );
    }
    let envelope: Envelope<serde_json::Value> =
        Envelope::err(err).with_meta(Meta::new(opts.trace_id.clone()));
    match opts.format {
        OutputFormat::Json => emit(&envelope),
        OutputFormat::Yaml => {
            let _ = emit_yaml(&envelope);
        }
        // Errors always stay JSON/YAML, never TOON.
        OutputFormat::Toon => emit(&envelope),
    }
    std::process::exit(code);
}

/// Exit code for a failed page/timeline fetch (bead twitter_cli-k8h):
/// `PageError::Http(status)` maps through the shared `twr-core` HTTP-status
/// table (401/403→77, 5xx→5, 226/429→4, …); transport/parse failures
/// (`Fatal`) keep the historical exit 6.
fn page_fetch_exit(err: &twr_client::PageError) -> i32 {
    match err {
        twr_client::PageError::Http(status) => {
            twr_core::ErrorKind::from_http_status(*status).exit_code()
        }
        _ => twr_core::ErrorKind::ContractDrift.exit_code(),
    }
}

fn run_cache_search(query: &str, max: usize) -> (serde_json::Value, i32) {
    let path = match twr_cache::default_db_path() {
        Some(p) => p,
        None => return (serde_json::json!({"error": "no home dir"}), 1),
    };
    let conn = match twr_cache::open(&path) {
        Ok(c) => c,
        Err(e) => return (serde_json::json!({"error": e.to_string()}), 7),
    };
    match twr_cache::search_tweets(&conn, query, max) {
        // SCHEMA.md tweet_list shape: {"tweets": Tweet[], "page": {...}}.
        // `query` is echoed top-level for the caller's convenience (the
        // cache stores no richer Tweet fields — see twr-cache::search_tweets).
        Ok(tweets) => {
            let returned = tweets.len();
            (
                serde_json::json!({
                    "tweets": tweets,
                    "query": query,
                    "page": {"returned": returned},
                }),
                0,
            )
        }
        Err(e) => (serde_json::json!({"error": e.to_string()}), 2),
    }
}

/// `twr watch`: `list` is a pure read. `add`/`remove` mutate the LOCAL
/// `~/.twr/cache.db` watchlist — no X network, no mutation budgets — but
/// they are still writes, so they pass the SAME §5.3 gate as every other
/// mutation (bead mew): `--dry-run` previews without touching the DB,
/// `--apply` (or a TTY `yes`) executes, a bare non-interactive call exits
/// 2, and `--policy` applies (watch ops are write-tier: `read_only` and
/// `engagement` both deny — the engagement whitelist is a closed set of X
/// ops and watch-add/remove are not on it).
fn run_watch(opts: &OutputOptions, op: WatchOp) -> (serde_json::Value, i32) {
    let path = match twr_cache::default_db_path() {
        Some(p) => p,
        None => return (serde_json::json!({"error": "no home dir"}), 1),
    };
    let conn = match twr_cache::open(&path) {
        Ok(c) => c,
        Err(e) => return (serde_json::json!({"error": e.to_string()}), 7),
    };
    match op {
        WatchOp::Add { handle } => {
            let operation = "watch-add";
            let handle = handle.trim_start_matches('@').to_string();
            if let Some(denied) = watch_write_gate(opts, operation, &handle) {
                return denied;
            }
            match twr_cache::watch_add(&conn, &handle) {
                Ok(()) => (serde_json::json!({"watched": true, "handle": handle}), 0),
                Err(e) => (serde_json::json!({"error": e.to_string()}), 7),
            }
        }
        WatchOp::Remove { handle } => {
            let operation = "watch-remove";
            let handle = handle.trim_start_matches('@').to_string();
            if let Some(denied) = watch_write_gate(opts, operation, &handle) {
                return denied;
            }
            match twr_cache::watch_remove(&conn, &handle) {
                Ok(true) => (serde_json::json!({"unwatched": true, "handle": handle}), 0),
                Ok(false) => (serde_json::json!({"error": "not on watchlist"}), 3),
                Err(e) => (serde_json::json!({"error": e.to_string()}), 7),
            }
        }
        WatchOp::List => match twr_cache::watch_list(&conn) {
            Ok(list) => (serde_json::json!({"watchlist": list}), 0),
            Err(e) => (serde_json::json!({"error": e.to_string()}), 7),
        },
    }
}

/// §5.3 gate for the local watchlist mutations. Returns `Some((data, code))`
/// when the invocation must stop (policy denial, ambiguous, preview,
/// cancelled); `None` means execute for real. Local-only writes skip the
/// X-mutation budgets — there is no network call to rate-limit.
fn watch_write_gate(
    opts: &OutputOptions,
    operation: &str,
    handle: &str,
) -> Option<(serde_json::Value, i32)> {
    use twr_core::{cancelled_data, dry_run_data, Decision};
    if !opts.policy.allows(operation) {
        return Some((
            serde_json::json!({"error": opts.policy.denial(operation), "outcome": "not_sent"}),
            2,
        ));
    }
    let stdin_is_tty = std::io::stdin().is_terminal();
    match twr_core::decide(&twr_core::ApplyInput {
        apply: opts.apply,
        dry_run: opts.dry_run,
        no_interactive: opts.no_interactive,
        stdin_is_tty,
    }) {
        Decision::Deny(msg) => Some((serde_json::json!({"error": msg, "outcome": "not_sent"}), 2)),
        Decision::Preview => {
            let mut d = dry_run_data(operation);
            d["handle"] = serde_json::json!(handle);
            d["local_only"] = serde_json::json!(true);
            Some((d, 0))
        }
        Decision::Prompt => {
            if opts.no_interactive {
                return Some((
                    serde_json::json!({"error": "needs --apply or --dry-run", "outcome": "not_sent"}),
                    2,
                ));
            }
            eprintln!(
                "This will {operation} \"{handle}\" (local watchlist only). Type 'yes' to proceed:"
            );
            let mut line = String::new();
            if std::io::stdin().read_line(&mut line).is_err() || line.trim().to_lowercase() != "yes"
            {
                let mut d = cancelled_data(operation);
                d["handle"] = serde_json::json!(handle);
                return Some((d, 0));
            }
            None
        }
        Decision::Execute => None,
        Decision::Cancelled => {
            let mut d = cancelled_data(operation);
            d["handle"] = serde_json::json!(handle);
            Some((d, 0))
        }
    }
}

/// Max one-shot delay (1h). Larger values are a usage error — this is a
/// delay primitive, not a scheduler (GUARDRAIL bead twitter_cli-5o3.1).
pub const MAX_FUTURE_DELAY_SECS: u64 = 3600;

/// Supported inner reads for `future`: read-only, single-shot.
pub fn future_allowed(command: &str) -> bool {
    matches!(command, "feed" | "search" | "user" | "tweet")
}

/// `twr future -d <secs> <read> [args...]`: one-shot delayed read (NOT
/// cron — GUARDRAIL bead twitter_cli-5o3.1). Sleeps, then runs the inner
/// read through the SAME runners as the direct command and returns its
/// `(kind, data, code)` — the emitted envelope is the inner command's, so
/// `twr future -d 5 feed` exits 0 having actually fetched the feed
/// (bead mew: previously it slept and returned `scheduled:true` without
/// executing anything).
///
/// Args mapping (positional, kept deliberately tiny — this is a delay
/// primitive, not a scheduler):
/// - `feed [tab] [max]`        tab: for-you|following (default for-you)
/// - `search <query> [max]`    bare query; operator flags are NOT parsed
///   here — pass a fully-formed query string
/// - `user <handle>`
/// - `tweet <id-or-url>`
async fn run_future(
    opts: &OutputOptions,
    config: &twr_config::TwrConfig,
    delay_secs: u64,
    command: String,
    args: Vec<String>,
) -> (&'static str, serde_json::Value, i32) {
    if delay_secs > MAX_FUTURE_DELAY_SECS {
        return (
            "error",
            serde_json::json!({"error": format!("delay over {MAX_FUTURE_DELAY_SECS}s is not a one-shot delay — use cron, not twr")}),
            2,
        );
    }
    if !future_allowed(&command) {
        return (
            "error",
            serde_json::json!({"error": format!("future supports read commands only (feed|search|user|tweet), not {command}")}),
            2,
        );
    }
    eprintln!("twr future: running `{command}` once after {delay_secs}s");
    tokio::time::sleep(std::time::Duration::from_secs(delay_secs)).await;
    let max = args
        .get(1)
        .and_then(|s| s.parse::<usize>().ok())
        .or_else(|| args.get(2).and_then(|s| s.parse::<usize>().ok()));
    match command.as_str() {
        "feed" => {
            let tab = args.first().cloned().unwrap_or_else(|| "for-you".into());
            let (d, code) = run_feed(opts, config, tab, max, None, false).await;
            ("tweet_list", d, code)
        }
        "search" => {
            let Some(query) = args.first() else {
                return (
                    "error",
                    serde_json::json!({"error": "future search needs a query argument"}),
                    2,
                );
            };
            let q = cli::search::SearchQuery {
                query: query.clone(),
                ..Default::default()
            };
            let (d, code) = run_search(opts, config, q, max, None, false).await;
            ("tweet_list", d, code)
        }
        "user" => {
            let Some(handle) = args.first() else {
                return (
                    "error",
                    serde_json::json!({"error": "future user needs a handle argument"}),
                    2,
                );
            };
            let (d, code) = run_user(opts, config, handle.clone()).await;
            ("user", d, code)
        }
        "tweet" => {
            let Some(id) = args.first() else {
                return (
                    "error",
                    serde_json::json!({"error": "future tweet needs an id-or-url argument"}),
                    2,
                );
            };
            let (d, code) = run_tweet(opts, config, id.clone(), false, None).await;
            ("tweet_detail", d, code)
        }
        _ => unreachable!("future_allowed gate above"),
    }
}

/// Headlines (issue #47): trending-search approximation until the Search
/// Navigation surface is reverse-engineered. Documented as fallback, not
/// the real feature. Output type `headline_list`.
async fn run_headlines(
    opts: &OutputOptions,
    config: &twr_config::TwrConfig,
    query: Option<String>,
    max: Option<usize>,
    filter: bool,
) -> (serde_json::Value, i32) {
    // Default query: X's server-side Top ranking does not reliably honor a
    // bare "min_faves:N" operator-only query for the internal API's
    // top-tweets/suggested surface (live-verified 2026-09-16: bare
    // "min_faves:1000" on Top returns [] while keyword queries and the same
    // operator query on Latest return data) -- likely a server-side
    // suggestion-pool behavior, not a transport/parse bug. Use a common-word
    // base query so the Top product always has a real pool, then apply the
    // engagement bar client-side via min_likes (same operator, same intent).
    let q = query.unwrap_or_else(|| "news lang:en".into());
    let sq = cli::search::SearchQuery {
        query: q.clone(),
        product: cli::search::SearchProduct::Top,
        min_likes: Some(1000),
        ..Default::default()
    };
    let (data, code) = run_search(opts, config, sq, max, None, filter).await;
    if code != 0 {
        return (data, code);
    }
    // Reshape tweet_list data into headline_list (ranked titles).
    let tweets = data.get("tweets").cloned().unwrap_or_default();
    (
        serde_json::json!({
            "headlines": tweets,
            "query": q,
            "fallback": "trending-search approximation; native Search Navigation surface not yet reverse-engineered",
        }),
        0,
    )
}

/// MCP tool dispatch: name + arguments → `(envelope JSON, exit code)`.
/// Read-only and offline-capable tools run fully; credential-gated tools
/// return their normal exit-77/2 envelopes as text (same contract as the
/// CLI). The exit code is propagated so `tools/call` can set `isError`
/// and failures serialize as `ok:false` envelopes — NEVER `ok:true`
/// (beads mew/oen/ajm).
async fn mcp_invoke(name: &str, args: &serde_json::Value) -> (String, i32) {
    // Minimal opts for MCP: JSON, fresh trace id, no write flags — MCP
    // exposes reads only (writes stay on the gated CLI path).
    let opts = OutputOptions::new(None);
    let cwd = std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
    let home = home_path();
    let (config, _) = twr_config::load(&cwd, home.as_deref());
    let max = args.get("max").and_then(|v| v.as_u64()).map(|v| v as usize);
    let cursor = args
        .get("cursor")
        .and_then(|v| v.as_str())
        .map(str::to_string);
    let str_arg = |key: &str| {
        args.get(key)
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string()
    };
    let (kind, data, code): (&str, serde_json::Value, i32) = match name {
        "status" => ("status", status_data(&opts), 0),
        "doctor" => {
            let (d, code) = doctor_data(false, &opts);
            ("doctor", d, code)
        }
        "query_ids" => ("query-ids", query_ids_data(), 0),
        "feed" => {
            let tab = args
                .get("tab")
                .and_then(|v| v.as_str())
                .unwrap_or("for-you")
                .to_string();
            let (d, code) = run_feed(&opts, &config, tab, max, cursor, false).await;
            ("tweet_list", d, code)
        }
        "search" => {
            let q = cli::search::SearchQuery {
                query: str_arg("query"),
                ..Default::default()
            };
            let (d, code) = run_search(&opts, &config, q, max, cursor, false).await;
            ("tweet_list", d, code)
        }
        "tweet" => {
            let (d, code) = run_tweet(&opts, &config, str_arg("id"), false, None).await;
            ("tweet_detail", d, code)
        }
        "show" => {
            let index = args.get("index").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
            let (d, code) = run_show(&opts, index);
            ("tweet_detail", d, code)
        }
        "article" => {
            let markdown = args
                .get("markdown")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let (d, code) = run_article(&opts, &config, str_arg("id"), markdown, None).await;
            ("article", d, code)
        }
        "list" => {
            let (d, code) = run_list(&opts, &config, str_arg("id"), max, false).await;
            ("tweet_list", d, code)
        }
        "user" => {
            let (d, code) = run_user(&opts, &config, str_arg("handle")).await;
            ("user", d, code)
        }
        "user_posts" => {
            let (d, code) = run_user_posts(&opts, &config, str_arg("handle"), max, false).await;
            ("tweet_list", d, code)
        }
        "followers" => {
            let (d, code) = run_followers(&opts, &config, str_arg("id"), max, cursor).await;
            ("user_list", d, code)
        }
        "following" => {
            let (d, code) = run_following(&opts, &config, str_arg("id"), max, cursor).await;
            ("user_list", d, code)
        }
        "headlines" => {
            let query = args
                .get("query")
                .and_then(|v| v.as_str())
                .map(str::to_string);
            let (d, code) = run_headlines(&opts, &config, query, max, false).await;
            ("headline_list", d, code)
        }
        "cache_search" => {
            let (d, code) = run_cache_search(&str_arg("query"), max.unwrap_or(20));
            ("tweet_list", d, code)
        }
        "watch_list" => {
            let (d, code) = run_watch(&opts, WatchOp::List);
            ("watchlist", d, code)
        }
        _ => {
            let err = twr_core::TwrError::new(
                twr_core::ErrorKind::UsagePolicyDenied,
                format!("MCP tool '{name}' not wired (use the CLI for writes)"),
            );
            let env: Envelope<serde_json::Value> = Envelope::err(err);
            return (serde_json::to_string(&env).unwrap_or_default(), 2);
        }
    };
    let meta = Meta::new(opts.trace_id.clone());
    let envelope: Envelope<serde_json::Value> = if code == 0 {
        Envelope::ok(kind, data).with_meta(meta)
    } else {
        // Same reconstruction the CLI emit path uses: ok:false + the
        // handler's own error/suggestion, never a wrapped success.
        Envelope::err(handler_error(code, &data)).with_meta(meta)
    };
    (serde_json::to_string(&envelope).unwrap_or_default(), code)
}

/// Backend-aware search: cookie path via run_search, api-v2 via Bearer GET.
#[allow(clippy::too_many_arguments)]
async fn run_search_v2aware(
    opts: &OutputOptions,
    config: &twr_config::TwrConfig,
    q: cli::search::SearchQuery,
    max: Option<usize>,
    cursor: Option<String>,
    filter: bool,
    scope: &str,
    backend: twr_v2::Backend,
) -> (serde_json::Value, i32) {
    let (routed, why) = twr_v2::route("search", backend);
    if routed == twr_v2::Backend::ApiV2 {
        // --cursor/--filter are cookie-backend features; the v2 search API
        // has no equivalents — reject loudly instead of silently dropping
        // them (bead 255).
        if cursor.is_some() || filter {
            return (
                serde_json::json!({"error": "api-v2 search does not support --cursor/--filter (cookie backend only)"}),
                2,
            );
        }
        return run_search_v2(opts, q, max, scope, why).await;
    }
    run_search(opts, config, q, max, cursor, filter).await
}

async fn run_search_v2(
    opts: &OutputOptions,
    q: cli::search::SearchQuery,
    max: Option<usize>,
    scope: &str,
    why: &str,
) -> (serde_json::Value, i32) {
    let token = match v2_bearer().await {
        Ok(t) => t,
        Err((d, c)) => return (d, c),
    };
    let sc = twr_v2::SearchScope::parse(scope).unwrap_or_default();
    let url = twr_v2::search_url(&q.raw_query(), sc, max.unwrap_or(20));
    let transport = match twr_client::WreqTransport::new_chrome() {
        Ok(t) => t,
        Err(e) => return (serde_json::json!({"error": format!("transport: {e}")}), 5),
    };
    let auth = format!("Bearer {token}");
    let headers = [("Authorization", auth.as_str())];
    let resp = match transport.get(&url, &headers).await {
        Ok(r) => r,
        Err(_) => return (serde_json::json!({"error": "v2 search failed"}), 5),
    };
    if resp.status == 429 {
        return (serde_json::json!({"error": "rate limited"}), 4);
    }
    if !(200..300).contains(&resp.status) {
        return (
            serde_json::json!({"error": format!("v2 search HTTP {}", resp.status)}),
            6,
        );
    }
    let payload: serde_json::Value = serde_json::from_slice(&resp.body).unwrap_or_default();
    let _ = opts;
    (
        serde_json::json!({"tweets": payload.get("data").cloned().unwrap_or_default(), "backend": "api-v2", "route_why": why}),
        0,
    )
}

/// Backend-aware tweet lookup.
async fn run_tweet_v2aware(
    opts: &OutputOptions,
    config: &twr_config::TwrConfig,
    id: String,
    reply_scope: String,
    conversation: bool,
    cursor: Option<String>,
) -> (serde_json::Value, i32) {
    let backend = twr_v2::Backend::parse(&opts.backend).unwrap_or_default();
    let (routed, why) = twr_v2::route("tweet", backend);
    if routed == twr_v2::Backend::ApiV2 {
        let token = match v2_bearer().await {
            Ok(t) => t,
            Err((d, c)) => return (d, c),
        };
        let rs = twr_v2::ReplyScope::parse(&reply_scope).unwrap_or_default();
        let tid = cli::ids::normalize_tweet_id(&id).unwrap_or(id);
        let url = twr_v2::tweet_url(&tid, rs);
        let transport = match twr_client::WreqTransport::new_chrome() {
            Ok(t) => t,
            Err(e) => return (serde_json::json!({"error": format!("transport: {e}")}), 5),
        };
        let auth = format!("Bearer {token}");
        let headers = [("Authorization", auth.as_str())];
        let resp = match transport.get(&url, &headers).await {
            Ok(r) => r,
            Err(_) => return (serde_json::json!({"error": "v2 tweet fetch failed"}), 5),
        };
        if resp.status == 429 {
            return (serde_json::json!({"error": "rate limited"}), 4);
        }
        if resp.status == 404 {
            return (serde_json::json!({"error": "tweet not found"}), 3);
        }
        if !(200..300).contains(&resp.status) {
            return (
                serde_json::json!({"error": format!("v2 tweet HTTP {}", resp.status)}),
                6,
            );
        }
        let payload: serde_json::Value = serde_json::from_slice(&resp.body).unwrap_or_default();
        let _ = why;
        return (
            serde_json::json!({"tweet": payload.get("data").cloned().unwrap_or_default(), "backend": "api-v2"}),
            0,
        );
    }
    // --conversation/--cursor are cookie-backend only; the v2 path above
    // uses reply_scope instead.
    run_tweet(opts, config, id, conversation, cursor).await
}

/// v2 post: text-only OR text+video. `video_path: None` → plain
/// `POST /2/tweets` (bead 255); `Some(path)` → chunked media upload with
/// STATUS poll first, then the same create call. `--alt-text` is recorded
/// in the envelope (v2 attaches it via a separate media-metadata call in
/// full PR #31 scope — noted, not silently dropped).
#[allow(clippy::too_many_arguments)]
async fn run_post_write_v2(
    opts: &OutputOptions,
    config: &twr_config::TwrConfig,
    text: String,
    reply_to: Option<String>,
    video_path: Option<String>,
    alt_text: Option<String>,
    idempotency_key: Option<String>,
) -> (serde_json::Value, i32) {
    let idempotency_key = scoped_idempotency_key("post-v2", idempotency_key);
    use twr_core::{cancelled_data, dry_run_data, Decision};
    let _ = config;
    // Same client-side validation as the cookie path (bead 0p9/255):
    // empty text and unparseable reply targets are usage errors (exit 2)
    // — they fail even on --dry-run, before budgets or the apply gate.
    if text.trim().is_empty() {
        return (
            serde_json::json!({"error": "post text is empty or whitespace", "outcome": "not_sent"}),
            2,
        );
    }
    // Normalize the reply target to a bare tweet id — `POST /2/tweets`
    // `reply.in_reply_to_tweet_id` requires the numeric id, not a URL.
    let reply_to = match reply_to {
        Some(r) => match cli::ids::normalize_tweet_id(&r) {
            Some(id) => Some(id),
            None => {
                return (
                    serde_json::json!({"error": format!("reply target is not a tweet ID or x.com URL: {r}"), "outcome": "not_sent"}),
                    2,
                )
            }
        },
        None => None,
    };
    // Validate the video attachment BEFORE the gate/budgets (same parity
    // as the cookie path's cli::write::validate_video): mime, readability,
    // and the 128MB cap — a bad --video must fail --dry-run too instead of
    // surfacing only inside v2_upload_video after the gate.
    if let Some(v) = video_path.as_deref() {
        if twr_v2::video::video_mime(std::path::Path::new(v)).is_none() {
            return (
                serde_json::json!({"error": format!("unsupported video (mp4/mov): {v}"), "outcome": "not_sent"}),
                2,
            );
        }
        match std::fs::metadata(v) {
            Ok(m) if m.is_file() => {
                if m.len() > twr_v2::video::MAX_VIDEO_BYTES {
                    return (
                        serde_json::json!({"error": "video over 128MB cap", "outcome": "not_sent"}),
                        2,
                    );
                }
            }
            _ => {
                return (
                    serde_json::json!({"error": format!("cannot read video: {v}"), "outcome": "not_sent"}),
                    7,
                )
            }
        }
    }
    // Fail CLOSED when no state dir exists (bead nku): budgets and
    // idempotency cannot be enforced, so refuse before any side effect.
    if let Err(e) = require_write_state() {
        return e;
    }
    // Same safety accounting as the cookie post path (bead tab): this is a
    // CreateTweet-family write — general budget + post cap/cooldown apply.
    if let Some(path) = twr_core::budget::default_log_path() {
        let limit = twr_core::budget::effective_budget(|k| std::env::var(k).ok());
        let today = twr_core::budget::today_utc();
        if let twr_core::BudgetCheck::Deny { used, limit } =
            twr_core::budget::check(&path, &today, limit)
        {
            return (
                serde_json::json!({"error": twr_core::budget::denial_suggestion(used, limit), "outcome": "not_sent"}),
                2,
            );
        }
    }
    {
        use twr_core::budget::PostCheck;
        let now_secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        if let Some(path) = twr_core::budget::default_post_log_path() {
            let limit = twr_core::budget::effective_post_budget(|k| std::env::var(k).ok());
            let interval = twr_core::budget::effective_post_min_interval(|k| std::env::var(k).ok());
            let today = twr_core::budget::today_utc();
            match twr_core::budget::check_post(&path, &today, limit, interval, now_secs) {
                PostCheck::DenyBudget { used, limit } => {
                    return (
                        serde_json::json!({"error": twr_core::budget::post_denial_suggestion(used, limit), "outcome": "not_sent"}),
                        2,
                    );
                }
                PostCheck::DenyCooldown { wait_secs } => {
                    return (
                        serde_json::json!({"error": twr_core::budget::post_cooldown_suggestion(wait_secs), "outcome": "not_sent"}),
                        2,
                    );
                }
                PostCheck::Allow { .. } => {}
            }
        }
    }
    if !opts.policy.allows("post") {
        return (
            serde_json::json!({"error": opts.policy.denial("post"), "outcome": "not_sent"}),
            2,
        );
    }
    let stdin_is_tty = std::io::stdin().is_terminal();
    match cli::write::gate(opts.apply, opts.dry_run, opts.no_interactive, stdin_is_tty) {
        Decision::Deny(msg) => {
            return (serde_json::json!({"error": msg, "outcome": "not_sent"}), 2)
        }
        Decision::Preview => return (dry_run_data("post"), 0),
        Decision::Prompt => {
            let what = video_path
                .as_deref()
                .map(|p| format!("video \"{p}\""))
                .unwrap_or_else(|| "a text post".to_string());
            eprintln!("This will post {what} with text \"{text}\". Type 'yes' to proceed:");
            let mut line = String::new();
            if std::io::stdin().read_line(&mut line).is_err() || line.trim().to_lowercase() != "yes"
            {
                return (cancelled_data("post"), 0);
            }
        }
        Decision::Execute => {}
        Decision::Cancelled => return (cancelled_data("post"), 0),
    }
    // Idempotency claim → `Prepared` (bead sxu). `Sent` is written
    // immediately before the POST /2/tweets create call below — upload
    // failures before that point are definite and leave `prepared`.
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let store_path = twr_core::idempotency::default_store_path();
    if let Some(key) = &idempotency_key {
        if let Some(p) = &store_path {
            match state_blocking(|| twr_core::idempotency::claim(p, key, now)) {
                Ok(twr_core::PreCheck::ReplayCached(result)) => {
                    return (
                        serde_json::json!({"idempotent_replay": true, "result": result}),
                        0,
                    )
                }
                Ok(twr_core::PreCheck::RefuseUnknown) => {
                    return (
                        serde_json::json!({"state": "unknown", "suggestion": twr_core::UNKNOWN_SUGGESTION}),
                        1,
                    )
                }
                Ok(twr_core::PreCheck::Proceed) => {}
                Err(e) => return (serde_json::json!({"error": e, "outcome": "not_sent"}), 2),
            }
        }
    }
    // Optional video upload (INIT → APPEND → FINALIZE → STATUS poll).
    // Text-only posts skip straight to the create call (bead 255).
    let media_id = match video_path.as_deref() {
        Some(vpath) => match v2_upload_video(vpath).await {
            Ok(id) => id,
            Err((d, c)) => return (d, c),
        },
        None => String::new(),
    };
    // CREATE the tweet (bead tab): the upload above only stages media —
    // without this POST the old code returned a fake success with
    // `"id": ""` and NO tweet was ever created. Now a real
    // `POST /2/tweets` with `media.media_ids` (+ optional reply target).
    // `Sent` + atomic budget reserve happen immediately before the wire,
    // same contract as the cookie path.
    let media_ids: Vec<String> = if media_id.is_empty() {
        Vec::new()
    } else {
        vec![media_id.clone()]
    };
    let body = twr_v2::backend::create_tweet_body(&text, &media_ids, reply_to.as_deref());
    let token = match v2_bearer().await {
        Ok(t) => t,
        Err((mut d, c)) => {
            d["outcome"] = serde_json::json!("not_sent");
            return (d, c);
        }
    };
    let transport = match twr_client::WreqTransport::new_chrome() {
        Ok(t) => t,
        Err(e) => {
            return (
                serde_json::json!({"error": format!("transport: {e}"), "outcome": "not_sent"}),
                5,
            )
        }
    };
    let auth = format!("Bearer {token}");
    let base = [("Authorization", auth.as_str())];
    let raw = serde_json::to_vec(&body).unwrap_or_default();
    // FAIL CLOSED on persistence error (bead 11c).
    if let Err(e) = idem_set(
        &store_path,
        idempotency_key.as_deref(),
        twr_core::WriteState::Sent,
        None,
        now,
    ) {
        return (
            serde_json::json!({"error": format!("could not persist idempotency state; refusing to send: {e}"), "outcome": "not_sent"}),
            5,
        );
    }
    if let Err(e) = reserve_budgets_at_send(true) {
        mark_prepared(&store_path, idempotency_key.as_deref(), now);
        return e;
    }
    let resp = match transport
        .post_json(twr_v2::backend::TWEETS_CREATE_URL, &base, &raw)
        .await
    {
        Ok(r) => r,
        Err(_) => {
            mark_unknown(&store_path, idempotency_key.as_deref());
            return (
                serde_json::json!({"state": "unknown", "suggestion": twr_core::UNKNOWN_SUGGESTION}),
                1,
            );
        }
    };
    if resp.status == 429 {
        mark_prepared(&store_path, idempotency_key.as_deref(), now);
        return (
            serde_json::json!({"error": "rate limited", "outcome": "rejected"}),
            4,
        );
    }
    if !(200..300).contains(&resp.status) {
        mark_http_write_result(&store_path, idempotency_key.as_deref(), now, resp.status);
        return (
            serde_json::json!({"error": format!("v2 tweet create failed: HTTP {}", resp.status), "outcome": write_http_outcome(resp.status)}),
            twr_core::ErrorKind::from_http_status(resp.status).exit_code(),
        );
    }
    let Some(new_id) = twr_v2::backend::parse_created_tweet_id(&resp.body) else {
        // HTTP 2xx but no data.id — ambiguous (may have landed); honest
        // `unknown`, never a fake empty-id success (bead tab/sxu).
        mark_unknown(&store_path, idempotency_key.as_deref());
        return (
            serde_json::json!({"error": "v2 tweet create returned no id (unexpected response shape) — the tweet may or may not have landed; check your timeline before retrying", "outcome": "unknown"}),
            6,
        );
    };
    let u01 = (now % 1000) as f64 / 1000.0;
    tokio::time::sleep(std::time::Duration::from_secs_f64(
        cli::write::write_delay_secs(u01),
    ))
    .await;
    let alt_recorded = alt_text.is_some();
    if let Err(e) = idem_set(
        &store_path,
        idempotency_key.as_deref(),
        twr_core::WriteState::Acknowledged,
        Some(serde_json::json!({"id": new_id})),
        now,
    ) {
        eprintln!("twr: write landed but idempotency ack failed: {e}");
    }
    let mut out = serde_json::json!({"id": new_id, "operation": "post", "backend": "api-v2", "alt_text_recorded": alt_recorded});
    if !media_id.is_empty() {
        out["media_id"] = serde_json::json!(media_id);
    }
    (out, 0)
}

/// v2 video upload: validate → INIT → raw-multipart APPEND → FINALIZE →
/// STATUS poll until `succeeded`. Returns the attachable `media_id`.
/// Errors are `(envelope, exit_code)` — the caller is already past the
/// idempotency `Prepared` claim, so every failure here is definite and
/// leaves the key retryable.
async fn v2_upload_video(video_path: &str) -> Result<String, (serde_json::Value, i32)> {
    let path = std::path::Path::new(video_path);
    let Some(mime) = twr_v2::video::video_mime(path) else {
        return Err((
            serde_json::json!({"error": format!("unsupported video (mp4/mov): {video_path}"), "outcome": "not_sent"}),
            2,
        ));
    };
    // Async read: up to 128MB must not park a tokio worker (bead a99).
    let data = match tokio::fs::read(path).await {
        Ok(d) => d,
        Err(_) => {
            return Err((
                serde_json::json!({"error": format!("cannot read video: {video_path}"), "outcome": "not_sent"}),
                7,
            ))
        }
    };
    if data.len() as u64 > twr_v2::video::MAX_VIDEO_BYTES {
        return Err((
            serde_json::json!({"error": "video over 128MB cap", "outcome": "not_sent"}),
            2,
        ));
    }
    let token = match v2_bearer().await {
        Ok(t) => t,
        Err((mut d, c)) => {
            d["outcome"] = serde_json::json!("not_sent");
            return Err((d, c));
        }
    };
    let transport = twr_client::WreqTransport::new_chrome().map_err(|e| {
        (
            serde_json::json!({"error": format!("transport: {e}"), "outcome": "not_sent"}),
            5,
        )
    })?;
    let auth = format!("Bearer {token}");
    let base = [("Authorization", auth.as_str())];
    // INIT
    let init = twr_v2::video::init_body(data.len() as u64, mime);
    let raw = serde_json::to_vec(&init).unwrap_or_default();
    let init_resp = transport
        .post_json(twr_v2::video::V2_UPLOAD_INIT_URL, &base, &raw)
        .await
        .map_err(|_| {
            (
                serde_json::json!({"error": "v2 video INIT failed", "outcome": "not_sent"}),
                5,
            )
        })?;
    if !(200..300).contains(&init_resp.status) {
        return Err((
            serde_json::json!({"error": format!("v2 video INIT HTTP {}", init_resp.status), "outcome": "not_sent"}),
            6,
        ));
    }
    let media_id = serde_json::from_slice::<serde_json::Value>(&init_resp.body)
        .ok()
        .and_then(|v| {
            v.pointer("/data/id")
                .and_then(|s| s.as_str())
                .map(str::to_string)
        })
        .unwrap_or_default();
    if media_id.is_empty() {
        return Err((
            serde_json::json!({"error": "v2 video INIT returned no media id", "outcome": "not_sent"}),
            6,
        ));
    }
    // APPEND segments — raw multipart bytes to
    // `POST /2/media/upload/{media_id}/append` (bead 93i), NOT base64 JSON.
    for (i, seg) in twr_v2::video::video_chunks(&data).iter().enumerate() {
        let boundary = format!("----twr-v2-upload-{media_id}-{i}");
        let parts = twr_v2::video::append_body(&media_id, i, seg, &boundary);
        let ct = twr_v2::video::append_content_type(&boundary);
        let mut owned: Vec<(String, String)> = base
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        owned.push(("Content-Type".into(), ct));
        let refs: Vec<(&str, &str)> = owned
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        match transport
            .post_json(&twr_v2::video::append_url(&media_id), &refs, &parts)
            .await
        {
            Ok(r) if (200..300).contains(&r.status) => {}
            Ok(r) => {
                return Err((
                    serde_json::json!({"error": format!("v2 video APPEND HTTP {}", r.status), "outcome": "not_sent"}),
                    6,
                ))
            }
            Err(_) => {
                return Err((
                    serde_json::json!({"error": "v2 video APPEND failed", "outcome": "not_sent"}),
                    5,
                ));
            }
        }
    }
    // FINALIZE — `POST /2/media/upload/{media_id}/finalize`.
    let raw = serde_json::to_vec(&serde_json::json!({})).unwrap_or_default();
    match transport
        .post_json(&twr_v2::video::finalize_url(&media_id), &base, &raw)
        .await
    {
        Ok(r) if (200..300).contains(&r.status) => {}
        Ok(r) => {
            return Err((
                serde_json::json!({"error": format!("v2 video FINALIZE HTTP {}", r.status), "outcome": "not_sent"}),
                6,
            ))
        }
        Err(_) => {
            return Err((
                serde_json::json!({"error": "v2 video FINALIZE failed", "outcome": "not_sent"}),
                5,
            ));
        }
    }
    // STATUS poll until succeeded (5s × 12) — GET with command=STATUS.
    let mut attempts = 0;
    loop {
        attempts += 1;
        let resp = transport
            .get(&twr_v2::video::status_url(&media_id), &base)
            .await
            .map_err(|_| {
                (
                    serde_json::json!({"error": "v2 video STATUS failed", "outcome": "not_sent"}),
                    5,
                )
            })?;
        match twr_v2::video::parse_status(&resp.body) {
            twr_v2::video::UploadStatus::Succeeded { .. } => break,
            twr_v2::video::UploadStatus::Failed { reason } => {
                return Err((
                    serde_json::json!({"error": reason, "outcome": "not_sent"}),
                    6,
                ));
            }
            _ if attempts >= twr_v2::video::STATUS_POLL_ATTEMPTS => {
                return Err((
                    serde_json::json!({"error": "video still processing after ~1min; retry later", "outcome": "not_sent"}),
                    4,
                ));
            }
            _ => {
                tokio::time::sleep(std::time::Duration::from_secs(
                    twr_v2::video::STATUS_POLL_DELAY_SECS,
                ))
                .await
            }
        }
    }
    Ok(media_id)
}

/// Login dispatch: cookie flow (existing) or api-v2 PKCE flow (bead p3c).
///
/// Step 1 (`--api-v2` without `--code`): persist the PKCE verifier/state
/// owner-only in `~/.twr/oauth2-pending.json` and print the authorize URL.
/// Step 2 (`--api-v2 --code <code|redirect-url>`): load the pending state,
/// exchange at `TOKEN_URL`, save `~/.twr/oauth2.json`. Interactive runs
/// without `--code` may also paste the code on stdin after the URL print.
async fn login_data_v2aware(
    cookie: Option<String>,
    guide: bool,
    api_v2: bool,
    client_id: Option<String>,
    code: Option<String>,
    opts: &OutputOptions,
) -> (serde_json::Value, i32) {
    if !api_v2 {
        return login_data(cookie, guide);
    }
    // Step 2: exchange a pasted code / redirect URL for tokens.
    if let Some(input) = code {
        return v2_login_exchange(&input).await;
    }
    let Some(cid) = client_id.filter(|c| !c.is_empty()) else {
        return (
            serde_json::json!({"error": "api-v2 login needs --client-id (X developer app) or TWR_CLIENT_ID"}),
            2,
        );
    };
    let verifier = twr_v2::oauth::new_verifier();
    let challenge = twr_v2::oauth::challenge_s256(&verifier);
    let state = twr_v2::oauth::new_state();
    let url = twr_v2::oauth::authorize_url(
        &cid,
        twr_v2::oauth::DEFAULT_REDIRECT_URI,
        twr_v2::oauth::DEFAULT_SCOPES,
        &state,
        &challenge,
    );
    // Persist PKCE state for the --code step; fail closed — without it the
    // exchange cannot succeed and the user would chase a dead end.
    let pending = twr_v2::oauth::PendingPkce {
        verifier,
        state: state.clone(),
        client_id: cid,
        redirect_uri: twr_v2::oauth::DEFAULT_REDIRECT_URI.to_string(),
        created_at_secs: std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0),
    };
    if let Some(p) = twr_v2::oauth::pending_path() {
        if let Err(e) = twr_v2::oauth::save_pending(&p, &pending) {
            return (
                serde_json::json!({"error": format!("cannot persist PKCE state ({e}); api-v2 login cannot complete")}),
                5,
            );
        }
    }
    // Interactive convenience: after printing the URL, accept the pasted
    // code/redirect on stdin unless --no-interactive forbids it.
    let interactive = !opts.no_interactive && std::io::stdin().is_terminal();
    if interactive {
        eprintln!("Open authorize_url, approve, then paste the redirect URL or code here (empty line to quit):");
        let mut line = String::new();
        if std::io::stdin().read_line(&mut line).is_ok() {
            let line = line.trim().to_string();
            if !line.is_empty() {
                return v2_login_exchange(&line).await;
            }
        }
    }
    (
        serde_json::json!({
            "authorize_url": url,
            "state": state,
            "next": "open authorize_url, approve, then run `twr login --api-v2 --code <code-or-redirect-url>` to exchange for tokens (stored in ~/.twr/oauth2.json)",
        }),
        0,
    )
}

/// Step 2 of api-v2 login (bead p3c): validate the pasted code/redirect
/// against the pending PKCE state, POST the authorization_code grant to
/// `TOKEN_URL`, and persist tokens owner-only.
async fn v2_login_exchange(input: &str) -> (serde_json::Value, i32) {
    let Some((code, redirect_state)) = twr_v2::oauth::extract_code(input) else {
        return (
            serde_json::json!({"error": "could not find a `code` in the input — paste the redirect URL or the bare code"}),
            2,
        );
    };
    let Some(pending_path) = twr_v2::oauth::pending_path() else {
        return (
            serde_json::json!({"error": "no home dir for PKCE state"}),
            5,
        );
    };
    let Some(pending) = twr_v2::oauth::load_pending(&pending_path) else {
        return (
            serde_json::json!({"error": "no pending api-v2 login (missing, stale >15min, or already completed) — re-run `twr login --api-v2` to start a new flow"}),
            2,
        );
    };
    // CSRF check: when the redirect carried a state it MUST match.
    if let Some(s) = &redirect_state {
        if *s != pending.state {
            return (
                serde_json::json!({"error": "state mismatch — this redirect belongs to a different login flow; restart `twr login --api-v2`"}),
                2,
            );
        }
    }
    let transport = match twr_client::WreqTransport::new_chrome() {
        Ok(t) => t,
        Err(e) => return (serde_json::json!({"error": format!("transport: {e}")}), 5),
    };
    let form = twr_v2::oauth::exchange_form(
        &code,
        &pending.redirect_uri,
        &pending.client_id,
        &pending.verifier,
    );
    let headers = [("Content-Type", "application/x-www-form-urlencoded")];
    let resp = match transport
        .post_json(twr_v2::oauth::TOKEN_URL, &headers, form.as_bytes())
        .await
    {
        Ok(r) => r,
        Err(_) => {
            return (
                serde_json::json!({"error": "token exchange request failed (network)"}),
                5,
            )
        }
    };
    if !(200..300).contains(&resp.status) {
        return (
            serde_json::json!({"error": format!("token exchange failed: HTTP {}", resp.status)}),
            6,
        );
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let mut tokens = match twr_v2::oauth::parse_token_response(
        &resp.body,
        now,
        twr_v2::oauth::DEFAULT_SCOPES.join(" ").as_str(),
    ) {
        Ok(t) => t,
        Err(e) => return (serde_json::json!({"error": e}), 6),
    };
    tokens.client_id = Some(pending.client_id.clone());
    let Some(token_path) = twr_v2::oauth::default_token_path() else {
        return (
            serde_json::json!({"error": "no home dir for token storage"}),
            5,
        );
    };
    if let Err(e) = twr_v2::oauth::save_tokens(&token_path, &tokens) {
        return (
            serde_json::json!({"error": format!("cannot save tokens to ~/.twr/oauth2.json: {e}")}),
            5,
        );
    }
    twr_v2::oauth::clear_pending(&pending_path);
    (
        serde_json::json!({
            "saved": true,
            "token_path": "~/.twr/oauth2.json",
            "expires_at_secs": tokens.expires_at_secs,
            "has_refresh_token": tokens.refresh_token.is_some(),
            "scope": tokens.scope,
        }),
        0,
    )
}

/// Load api-v2 tokens, transparently refreshing via the `refresh_token`
/// grant when expired (bead p3c). Centralized so EVERY v2 path — search,
/// tweet read, text post, video post — shares the same expiry handling.
/// Returns the usable access token, or an error envelope + exit code.
async fn v2_bearer() -> Result<String, (serde_json::Value, i32)> {
    let missing = || {
        (
            serde_json::json!({"error": "api-v2 backend needs OAuth2: run `twr login --api-v2` first"}),
            77,
        )
    };
    let Some(path) = twr_v2::oauth::default_token_path() else {
        return Err(missing());
    };
    let Some(tokens) = twr_v2::oauth::load_tokens(&path) else {
        return Err(missing());
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    if !tokens.is_expired(now) {
        return Ok(tokens.access_token);
    }
    // Expired: try the refresh_token grant before giving up.
    let (Some(refresh), Some(client_id)) = (tokens.refresh_token.clone(), tokens.client_id.clone())
    else {
        return Err((
            serde_json::json!({"error": "api-v2 access token expired and no usable refresh token; re-run `twr login --api-v2`"}),
            77,
        ));
    };
    let transport = twr_client::WreqTransport::new_chrome()
        .map_err(|e| (serde_json::json!({"error": format!("transport: {e}")}), 5))?;
    let form = twr_v2::oauth::refresh_form(&refresh, &client_id);
    let headers = [("Content-Type", "application/x-www-form-urlencoded")];
    let resp = transport
        .post_json(twr_v2::oauth::TOKEN_URL, &headers, form.as_bytes())
        .await
        .map_err(|_| {
            (
                serde_json::json!({"error": "token refresh request failed (network)"}),
                5,
            )
        })?;
    if !(200..300).contains(&resp.status) {
        return Err((
            serde_json::json!({"error": format!("token refresh failed: HTTP {}", resp.status)}),
            77,
        ));
    }
    let mut fresh = twr_v2::oauth::parse_token_response(&resp.body, now, tokens.scope.as_str())
        .map_err(|e| (serde_json::json!({"error": e}), 6))?;
    // X may omit refresh_token on refresh — keep the old one (bead p3c).
    if fresh.refresh_token.is_none() {
        fresh.refresh_token = tokens.refresh_token.clone();
    }
    fresh.client_id = Some(client_id);
    if let Err(e) = twr_v2::oauth::save_tokens(&path, &fresh) {
        eprintln!("twr: token refresh succeeded but could not persist: {e}");
    }
    Ok(fresh.access_token)
}

/// Live query-ID rescrape for `doctor --refresh` (bead hoi): fetch the
/// x.com homepage, extract `client-web` bundle URLs, fetch each bundle,
/// scan for `queryId`/`operationName` pairs, and persist every hit into
/// the 24h disk cache (`~/.twr/query-ids.json` or `TWR_STATE_DIR`).
/// Returns `(ops_found, per-bundle error strings)`. Best-effort: a failed
/// homepage or bundle fetch is reported, never fatal — the shipped
/// baseline still resolves everything the rescrape missed.
async fn rescrape_query_ids() -> (usize, Vec<String>) {
    let transport = match twr_client::WreqTransport::new_chrome() {
        Ok(t) => t,
        Err(e) => return (0, vec![format!("transport: {e}")]),
    };
    let headers = [
        ("Accept", "text/html,application/xhtml+xml"),
        ("Accept-Language", "en-US,en;q=0.9"),
    ];
    let home = match transport.get("https://x.com/", &headers).await {
        Ok(r) if (200..300).contains(&r.status) => r,
        Ok(r) => return (0, vec![format!("homepage HTTP {}", r.status)]),
        Err(e) => return (0, vec![format!("homepage fetch: {e}")]),
    };
    let html = String::from_utf8_lossy(&home.body).into_owned();
    let urls = twr_graphql::scrape::bundle_urls(&html);
    if urls.is_empty() {
        return (0, vec!["homepage listed no client-web bundles".into()]);
    }
    // Fetch bundles (public static content — no cookies off x.com).
    // Bounded by scrape::MAX_CHUNKS, fetched WORKERS-at-a-time: up to 800
    // serial GETs made `doctor --refresh` take minutes (bead xhg).
    let urls: Vec<String> = urls.into_iter().take(twr_graphql::MAX_CHUNKS).collect();
    let transport = std::sync::Arc::new(transport);
    let urls = std::sync::Arc::new(urls);
    let next = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let workers = twr_graphql::WORKERS.min(urls.len());
    let mut set = tokio::task::JoinSet::new();
    for _ in 0..workers {
        let transport = transport.clone();
        let urls = urls.clone();
        let next = next.clone();
        set.spawn(async move {
            // (index, url, outcome) — index keeps error order stable.
            let mut out = Vec::new();
            loop {
                let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                if i >= urls.len() {
                    break;
                }
                let url = urls[i].clone();
                let res = match transport.get(&url, &[]).await {
                    Ok(r) if (200..300).contains(&r.status) => {
                        Ok(String::from_utf8_lossy(&r.body).into_owned())
                    }
                    Ok(r) => Err(format!("{url}: HTTP {}", r.status)),
                    Err(e) => Err(format!("{url}: {e}")),
                };
                out.push((i, url, res));
            }
            out
        });
    }
    let mut fetched: Vec<(usize, String, Result<String, String>)> = Vec::new();
    while let Some(joined) = set.join_next().await {
        match joined {
            Ok(mut items) => fetched.append(&mut items),
            Err(e) => return (0, vec![format!("bundle fetch task: {e}")]),
        }
    }
    fetched.sort_by_key(|(i, _, _)| *i);
    let mut bodies: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    let mut errors = Vec::new();
    for (_, url, res) in fetched {
        match res {
            Ok(body) => {
                bodies.insert(url, body);
            }
            Err(e) => errors.push(e),
        }
    }
    let found = twr_graphql::scrape::rescrape(&html, |u| bodies.get(u).cloned());
    if found.is_empty() {
        return (0, errors);
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    if let Some(path) = twr_graphql::cache::default_cache_path() {
        // One load+serialize+atomic write for the whole rescrape — per-op
        // `put` would cycle the file once per discovered op.
        let entries: Vec<(String, String)> = found
            .iter()
            .map(|(op, qid)| (op.clone(), qid.clone()))
            .collect();
        let _ = twr_graphql::cache::put_many(&path, &entries, now);
    }
    (found.len(), errors)
}

/// doctor + optional live P0-4 probe: real UserByScreenName call for HANDLE.
/// Opt-in only (touches x.com with the user's session). Returns the probe as
/// an extra check entry; exit follows the worst check.
async fn doctor_data_probe(
    refresh: bool,
    probe_user: Option<String>,
    opts: &OutputOptions,
    config: &twr_config::TwrConfig,
) -> (serde_json::Value, i32) {
    // `doctor --refresh` (bead hoi): REAL live rescrape — fetch x.com's
    // client-web bundles, extract queryId/operationName pairs, persist
    // hits into the 24h disk cache. Previously this only changed a detail
    // string while the documented recovery path did not exist.
    let mut refresh_note: Option<serde_json::Value> = None;
    if refresh {
        let (found, errors) = rescrape_query_ids().await;
        refresh_note = Some(serde_json::json!({
            "check": "QUERY_ID_REFRESH",
            "status": if errors.is_empty() { "pass" } else { "warn" },
            "detail": {"ops_rescanned": found, "bundle_errors": errors.len()},
            "suggestion": if errors.is_empty() { serde_json::Value::Null } else { serde_json::Value::String(format!("{} bundle fetch(es) failed; partial refresh", errors.len())) },
        }));
    }
    let (mut data, mut code) = doctor_data(refresh, opts);
    if let (Some(entry), Some(checks)) = (
        refresh_note,
        data.get_mut("checks").and_then(|c| c.as_array_mut()),
    ) {
        checks.push(entry);
    }
    let Some(handle) = probe_user else {
        return (data, code);
    };
    let (udata, ucode) = run_user(opts, config, handle.clone()).await;
    let entry = if ucode == 0 {
        code = code.max(0);
        serde_json::json!({
            "check": "LIVE_PROBE",
            "status": "pass",
            "detail": {"handle": handle, "id": udata.get("id"), "name": udata.get("name")},
        })
    } else {
        code = code.max(ucode);
        serde_json::json!({
            "check": "LIVE_PROBE",
            "status": "fail",
            "detail": {"handle": handle, "exit": ucode, "error": udata},
        })
    };
    if let Some(checks) = data.get_mut("checks").and_then(|c| c.as_array_mut()) {
        checks.push(entry);
    }
    (data, code)
}

#[cfg(test)]
mod note_tweet_routing_tests {
    use super::*;

    #[test]
    fn standard_length_never_flips_to_note_tweet() {
        // Regression guard mirroring upstream PR #64's explicit test: a
        // routing bug that always uses CreateNoteTweet would silently
        // change behavior for every existing "post"/"quote" caller.
        for text in ["hi", "a normal tweet", &"x".repeat(280)] {
            assert!(!cli::write::needs_note_tweet(text), "{text}");
        }
        assert!(cli::write::needs_note_tweet(&"x".repeat(281)));
    }

    #[test]
    fn policy_gate_fires_before_length_routing() {
        // §5.3: policy.allows("post")/("quote") must be checked with the
        // SAME operation string regardless of length — no "post_long" op
        // string, and read_only denies a long-form attempt identically to
        // a normal-length one (exit 2, same message shape).
        assert!(!twr_core::Policy::ReadOnly.allows("post"));
        assert!(!twr_core::Policy::ReadOnly.allows("quote"));
        assert!(twr_core::Policy::Write.allows("post"));
        assert!(twr_core::Policy::Write.allows("quote"));
        // No new policy.rs entry needed: "post"/"quote" cover both paths.
    }
}

#[cfg(test)]
mod list_write_tests {
    use super::*;

    #[test]
    fn operation_strings_match_policy_whitelist_convention() {
        // CLI subcommand names (not GraphQL op names) — must stay in sync
        // with Policy::allows() or the gate silently never fires.
        let cases: Vec<(ListWriteArgs, &str, &str)> = vec![
            (
                ListWriteArgs::Create {
                    name: "N".into(),
                    description: None,
                    private: false,
                    idempotency_key: None,
                },
                "list-create",
                "CreateList",
            ),
            (
                ListWriteArgs::Edit {
                    id: "L".into(),
                    name: "N".into(),
                    description: "D".into(),
                    private: false,
                    idempotency_key: None,
                },
                "list-edit",
                "UpdateList",
            ),
            (
                ListWriteArgs::Delete {
                    id: "L".into(),
                    idempotency_key: None,
                },
                "list-delete",
                "DeleteList",
            ),
            (
                ListWriteArgs::AddMember {
                    list_id: "L".into(),
                    user_id: "U".into(),
                    idempotency_key: None,
                },
                "list-add-member",
                "ListAddMember",
            ),
            (
                ListWriteArgs::RemoveMember {
                    list_id: "L".into(),
                    user_id: "U".into(),
                    idempotency_key: None,
                },
                "list-remove-member",
                "ListRemoveMember",
            ),
            (
                ListWriteArgs::Follow {
                    id: "L".into(),
                    idempotency_key: None,
                },
                "list-follow",
                "ListSubscribe",
            ),
            (
                ListWriteArgs::Unfollow {
                    id: "L".into(),
                    idempotency_key: None,
                },
                "list-unfollow",
                "ListUnsubscribe",
            ),
            (
                ListWriteArgs::Pin {
                    id: "L".into(),
                    idempotency_key: None,
                },
                "list-pin",
                "UpdatePinnedTimelines",
            ),
            (
                ListWriteArgs::Unpin {
                    id: "L".into(),
                    idempotency_key: None,
                },
                "list-unpin",
                "UpdatePinnedTimelines",
            ),
        ];
        for (args, op, gql) in cases {
            assert_eq!(args.operation(), op);
            assert_eq!(args.graphql().0, gql);
            assert!(twr_graphql::fallback_query_id(gql).is_some(), "{gql}");
        }
    }

    #[test]
    fn write_tier_denied_under_engagement_and_read_only() {
        use twr_core::Policy;
        for op in ["list-create", "list-edit", "list-delete"] {
            assert!(!Policy::Engagement.allows(op));
            assert!(!Policy::ReadOnly.allows(op));
        }
        for op in [
            "list-follow",
            "list-unfollow",
            "list-pin",
            "list-unpin",
            "list-add-member",
            "list-remove-member",
        ] {
            assert!(Policy::Engagement.allows(op));
        }
    }

    #[test]
    fn already_member_and_not_found_classifiers() {
        assert!(is_already_member_message("User is already a member"));
        assert!(is_already_member_message("not a member of this list"));
        assert!(!is_already_member_message("rate limited"));
        assert!(is_not_found_payload(
            b"{\"errors\":[{\"message\":\"List not found\"}]}"
        ));
        assert!(!is_not_found_payload(b"{\"data\":{\"ok\":true}}"));
    }

    #[test]
    fn created_list_id_covers_known_shapes() {
        let p = serde_json::json!({"data": {"create_list": {"list": {"id_str": "L1"}}}});
        assert_eq!(extract_created_list_id(&p).as_deref(), Some("L1"));
        let p2 = serde_json::json!({"data": {"list": {"rest_id": "L2"}}});
        assert_eq!(extract_created_list_id(&p2).as_deref(), Some("L2"));
        assert!(extract_created_list_id(&serde_json::json!({"data": {}})).is_none());
    }
}

#[cfg(test)]
mod user_tab_tests {
    use super::*;

    #[test]
    fn user_tab_vars_match_agentic_x_shape() {
        // agentic-x `user_tab_variables` LIVE-CAPTURED 2026-07-26: the tab
        // ops take this exact bundle — notably WITHOUT UserTweets'
        // `withQuickPromoteEligibilityTweetFields` (strict validation 404s).
        let v = user_tab_vars("123", 20);
        assert_eq!(v["userId"], "123");
        assert_eq!(v["count"], 20);
        assert_eq!(v["includePromotedContent"], false);
        assert_eq!(v["withClientEventToken"], false);
        assert_eq!(v["withBirdwatchNotes"], false);
        assert_eq!(v["withVoice"], true);
        assert!(v.get("withQuickPromoteEligibilityTweetFields").is_none());
        assert!(v.get("withV2Timeline").is_none());
    }

    #[test]
    fn user_tab_wires_to_right_operation_per_command() {
        // The dispatch arms must pass the op matching the subcommand —
        // a copy-paste swap here would silently query the wrong tab.
        // (Compile-time anchor: both ops exist in the resolver baseline.)
        for op in ["UserRepliesTimeline", "UserMedia"] {
            assert!(twr_graphql::fallback_query_id(op).is_some(), "{op}");
            assert!(cli::instructions::for_operation(op)(&serde_json::json!({
                "data": {"user": {"result": {"timeline": {"timeline": {"instructions": []}}}}}
            }))
            .is_some());
        }
    }
}

#[cfg(test)]
mod bookmark_folder_tests {
    use super::*;

    #[test]
    fn since_filter_keeps_only_tweets_on_or_after_cutoff() {
        let mk = |created_at: &str| twr_model::Tweet {
            id: "1".into(),
            text: "t".into(),
            author: twr_model::Author {
                id: "u".into(),
                name: "N".into(),
                screen_name: "s".into(),
                profile_image_url: String::new(),
                verified: false,
                following: None,
                followed_by: None,
            },
            metrics: twr_model::Metrics {
                likes: 0,
                retweets: 0,
                replies: 0,
                quotes: 0,
                views: 0,
                bookmarks: 0,
            },
            created_at: created_at.into(),
            lang: String::new(),
            media: vec![],
            urls: vec![],
            is_retweet: false,
            retweeted_by: None,
            quoted_tweet: None,
            score: None,
            article_title: None,
            article_text: None,
            is_subscriber_only: false,
            is_promoted: false,
            conversation_id: None,
            in_reply_to_status_id: None,
            grok_translated_post_with_availability: None,
            grok_translated_post: None,
            possibly_sensitive: None,
            display_text_range: None,
            mentions: None,
            in_reply_to_user_id: None,
            in_reply_to_screen_name: None,
            edit_control: None,
            favorited: None,
            retweeted: None,
            bookmarked: None,
            has_birdwatch_notes: None,
        };
        let tweets = vec![
            mk("Mon Jan 01 00:00:00 +0000 2024"),
            mk("Wed Jan 15 12:00:00 +0000 2025"),
            mk("not a date"),
        ];
        let kept = filter_tweets_since(tweets, "2025-01-01");
        assert_eq!(kept.len(), 1);
        assert!(kept[0].created_at.contains("2025"));
    }

    #[test]
    fn since_filter_with_bad_cutoff_passes_everything_through() {
        let mk = |created_at: &str| twr_model::Tweet {
            id: "1".into(),
            text: "t".into(),
            author: twr_model::Author {
                id: "u".into(),
                name: "N".into(),
                screen_name: "s".into(),
                profile_image_url: String::new(),
                verified: false,
                following: None,
                followed_by: None,
            },
            metrics: twr_model::Metrics {
                likes: 0,
                retweets: 0,
                replies: 0,
                quotes: 0,
                views: 0,
                bookmarks: 0,
            },
            created_at: created_at.into(),
            lang: String::new(),
            media: vec![],
            urls: vec![],
            is_retweet: false,
            retweeted_by: None,
            quoted_tweet: None,
            score: None,
            article_title: None,
            article_text: None,
            is_subscriber_only: false,
            is_promoted: false,
            conversation_id: None,
            in_reply_to_status_id: None,
            grok_translated_post_with_availability: None,
            grok_translated_post: None,
            possibly_sensitive: None,
            display_text_range: None,
            mentions: None,
            in_reply_to_user_id: None,
            in_reply_to_screen_name: None,
            edit_control: None,
            favorited: None,
            retweeted: None,
            bookmarked: None,
            has_birdwatch_notes: None,
        };
        let tweets = vec![mk("Mon Jan 01 00:00:00 +0000 2024")];
        assert_eq!(filter_tweets_since(tweets, "not-a-date").len(), 1);
    }

    #[test]
    fn naive_ymd_parses_strictly() {
        assert_eq!(naive_ymd("2025-01-15"), Some((2025, 1, 15)));
        assert_eq!(naive_ymd("2025-13-01"), None);
        assert_eq!(naive_ymd("2025-01"), None);
        assert_eq!(naive_ymd("2025-01-01-extra"), None);
    }
}

#[cfg(test)]
mod future_tests {
    use super::*;

    #[test]
    fn future_rejects_cron_scale_and_writes() {
        assert!(future_allowed("feed"));
        assert!(!future_allowed("post"));
        const { assert!(MAX_FUTURE_DELAY_SECS <= 3600) }
    }
}

#[cfg(test)]
mod user_list_tests {
    use super::*;
    use serde_json::json;

    /// Mirrors the real Followers/Following GraphQL shape captured live
    /// against x.com on 2026-09-16 (NASA's followers): a `TimelineAddEntries`
    /// instruction with `TimelineUser` items plus a Bottom-cursor sibling.
    fn payload_with(users: Vec<serde_json::Value>, cursor: &str) -> serde_json::Value {
        let mut entries: Vec<serde_json::Value> = users
            .into_iter()
            .map(|u| {
                json!({
                    "content": {
                        "__typename": "TimelineTimelineItem",
                        "itemContent": {
                            "__typename": "TimelineUser",
                            "user_results": { "result": u }
                        }
                    }
                })
            })
            .collect();
        entries.push(json!({
            "content": { "__typename": "TimelineTimelineCursor", "cursorType": "Bottom", "value": cursor }
        }));
        json!({
            "data": { "user": { "result": { "timeline": { "timeline": {
                "instructions": [
                    { "type": "TimelineClearCache" },
                    { "type": "TimelineAddEntries", "entries": entries }
                ]
            }}}}}
        })
    }

    fn spacex() -> serde_json::Value {
        json!({
            "rest_id": "34743251",
            "legacy": { "screen_name": "SpaceX", "name": "SpaceX", "followers_count": 41898624 }
        })
    }

    #[test]
    fn extracts_real_shaped_users_and_bottom_cursor() {
        let payload = payload_with(vec![spacex()], "0|NEXT");
        let data = extract_user_list(&payload, Some(3));
        assert_eq!(data["users"][0]["screen_name"], "SpaceX");
        assert_eq!(data["users"][0]["followers_count"], 41898624);
        assert_eq!(data["page"]["returned"], 1);
        assert_eq!(data["page"]["nextCursor"], "0|NEXT");
    }

    #[test]
    fn honors_max_by_truncating_first_page_overflow() {
        // Live-found 2026-09-21: `followers --max 3` returned 70 users —
        // a single page can carry more entries than requested, and the old
        // code never truncated (page.returned lied about maxRequested).
        let payload = payload_with(vec![spacex(), spacex(), spacex()], "0|NEXT");
        let data = extract_user_list(&payload, Some(2));
        assert_eq!(data["users"].as_array().unwrap().len(), 2);
        assert_eq!(data["page"]["returned"], 2);
        assert_eq!(data["page"]["maxRequested"], 2);
    }

    #[test]
    fn empty_timeline_yields_empty_users_not_an_error() {
        // A real 0-follower account: only cursor entries, no TimelineUser
        // items -- this MUST still be `ok:true` with an empty list, not
        // conflated with a fetch failure (regression guard for the bug this
        // function replaced, which always returned `users:[]` even when the
        // payload actually had real users to extract).
        let payload = payload_with(vec![], "-1|NONE");
        let data = extract_user_list(&payload, Some(3));
        assert_eq!(data["users"].as_array().unwrap().len(), 0);
        assert_eq!(data["page"]["returned"], 0);
    }

    #[test]
    fn unavailable_users_are_skipped_not_pushed_as_empty_profiles() {
        let unavailable = json!({ "__typename": "UserUnavailable" });
        let payload = payload_with(vec![unavailable, spacex()], "0|NEXT");
        let data = extract_user_list(&payload, Some(3));
        // Only SpaceX should survive -- the UserUnavailable entry must be
        // dropped, not turned into a garbage/empty UserProfile.
        assert_eq!(data["users"].as_array().unwrap().len(), 1);
        assert_eq!(data["users"][0]["screen_name"], "SpaceX");
    }

    /// Issue #2 (2026-10-18): a numeric id with `--max 100` returned 50
    /// users for an account that follows 63, and the page object said
    /// `truncated: false` next to a `nextCursor` -- which reads as "nothing
    /// more" while `returned < maxRequested`. "There is more" is `hasMore`
    /// everywhere else in the envelope; this shape never set it.
    #[test]
    fn a_cursor_below_max_requested_is_reported_as_has_more() {
        let payload = payload_with(vec![spacex(), spacex()], "0|NEXT");
        let data = extract_user_list(&payload, Some(100));
        assert_eq!(data["page"]["returned"], 2);
        assert_eq!(data["page"]["maxRequested"], 100);
        assert_eq!(data["page"]["hasMore"], true);
        assert_eq!(data["page"]["nextCursor"], "0|NEXT");
        // `truncated` keeps its documented meaning: partial data from a
        // rate limit, which never reaches this shape.
        assert_eq!(data["page"]["truncated"], false);
    }

    #[test]
    fn a_list_that_ends_has_no_cursor_and_no_has_more() {
        // X either omits the Bottom cursor entry or sends an empty value;
        // neither is a cursor the caller can resume from.
        for payload in [
            payload_with(vec![spacex()], ""),
            json!({
                "data": { "user": { "result": { "timeline": { "timeline": {
                    "instructions": [
                        { "type": "TimelineClearCache" },
                        { "type": "TimelineAddEntries", "entries": [
                            { "content": { "itemContent": { "user_results": { "result": spacex() } } } }
                        ]}
                    ]
                }}}}}
            }),
        ] {
            let data = extract_user_list(&payload, Some(100));
            assert_eq!(data["page"]["truncated"], false);
            assert!(data["page"].get("hasMore").is_none());
            assert!(data["page"].get("nextCursor").is_none());
        }
    }

    /// A payload that names no user used to reach the caller as an empty
    /// list -- the same thing an account with no followers produces.
    #[test]
    fn a_payload_without_a_user_result_is_reported_as_not_found() {
        for payload in [
            json!({ "data": { "user": { "result": {} } } }),
            json!({ "data": { "user": { "result": { "__typename": "UserUnavailable" } } } }),
            json!({ "data": {} }),
        ] {
            let (data, code) = user_list_target_error(&payload).expect("should be an error");
            assert_eq!(code, 3);
            assert_eq!(data["error"], "user not found or not visible");
        }
    }

    #[test]
    fn a_payload_with_a_user_result_is_not_an_error() {
        let payload = payload_with(vec![spacex()], "0|NEXT");
        assert!(user_list_target_error(&payload).is_none());
    }
}

/// Bead o1l.1.8 §3 — catalog parity anchor: every P6.1 command/type the
/// dispatch arms emit a `kind` for must appear in BOTH `schema_data` and
/// `commands_data`, or `twr schema`/`twr commands` silently omit a live
/// command. Add new P6.1-family entries here, not in a second test.
#[cfg(test)]
mod p61_catalog_tests {
    use super::*;
    use std::collections::HashSet;

    fn schema_names() -> HashSet<String> {
        schema_data()["commands"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["name"].as_str().unwrap().to_string())
            .collect()
    }

    fn commands_names() -> HashSet<String> {
        commands_data()
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["name"].as_str().unwrap().to_string())
            .collect()
    }

    #[test]
    fn p61_commands_present_in_both_catalogs() {
        // (dispatch kind, schema/commands names covering it). Kinds are
        // asserted separately in dispatch (see arms); here we pin the
        // CATALOG side: bookmarks --folders/--folder, user-replies,
        // user-media, mentions, notifications, lists, list-members.
        let schema = schema_names();
        let commands = commands_names();
        for name in [
            "bookmarks --folders",
            "bookmarks --folder",
            "user-replies",
            "user-media",
            "mentions",
            "notifications",
            "lists",
            "list-members",
        ] {
            assert!(schema.contains(name), "{name} missing from schema_data");
            assert!(
                commands.contains(name) || commands.iter().any(|c| c.starts_with(name)),
                "{name} missing from commands_data"
            );
        }
    }

    /// Bead oen: `twr commands`/`twr schema` are generated from the clap
    /// enum — this test is the parity anchor that keeps them complete.
    /// Every top-level subcommand must appear in the catalog with a real
    /// envelope type (never "unknown").
    #[test]
    fn catalog_covers_every_clap_subcommand() {
        let entries = catalog_entries();
        let names: HashSet<&str> = entries.iter().map(|(n, _, _)| n.as_str()).collect();
        for sub in Cli::command().get_subcommands() {
            let name = sub.get_name();
            assert!(names.contains(name), "{name} missing from catalog");
            assert_ne!(
                envelope_type_of(name),
                "unknown",
                "{name} has no envelope type"
            );
        }
    }

    #[test]
    fn p61_dispatch_kinds_have_matching_schema_types() {
        // The envelope `type` each P6.1 arm emits must be a documented
        // SCHEMA.md type: tweet_list (folder/replies/media), notification_list
        // (mentions/notifications), list_list (lists), user_list (members),
        // bookmark_folder_list (folders).
        let schema = schema_data();
        let types: HashSet<&str> = schema["commands"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["type"].as_str().unwrap())
            .collect();
        for t in [
            "tweet_list",
            "notification_list",
            "list_list",
            "user_list",
            "bookmark_folder_list",
        ] {
            assert!(types.contains(t), "{t} missing from schema catalog");
        }
    }
}

/// Bead o1l.5.4 §2 (catalog half) — same parity anchor as p61_catalog_tests
/// but for the DM family: dm-list/dm-read/dm-send must appear in BOTH
/// catalogs with their envelope types (dm_list/dm_message_list/write_result),
/// or `twr schema`/`twr commands` silently omit a live command.
#[cfg(test)]
mod p65_catalog_tests {
    use super::*;
    use std::collections::HashMap;

    #[test]
    fn p65_dm_commands_present_in_both_catalogs_with_types() {
        let schema = schema_data();
        let got: HashMap<&str, &str> = schema["commands"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| (c["name"].as_str().unwrap(), c["type"].as_str().unwrap()))
            .collect();
        for (name, want_type) in [
            ("dm-list", "dm_list"),
            ("dm-read", "dm_message_list"),
            ("dm-send", "write_result"),
        ] {
            assert_eq!(got.get(name), Some(&want_type), "{name} type drift");
        }
        let commands = commands_data();
        let names: Vec<&str> = commands
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["name"].as_str().unwrap())
            .collect();
        for name in ["dm-list", "dm-read", "dm-send"] {
            assert!(names.contains(&name), "{name} missing from commands_data");
        }
    }
}

/// The human view of a user list (`followers`, `following`, `list-members`).
/// A list of users is for scanning, not for reading as JSON, and an empty
/// one has to say so rather than render a header over nothing.
#[cfg(test)]
mod human_user_list_tests {
    use super::*;
    use serde_json::json;

    fn profile() -> twr_model::UserProfile {
        twr_model::UserProfile {
            id: "34743251".into(),
            name: "SpaceX".into(),
            screen_name: "SpaceX".into(),
            bio: String::new(),
            location: String::new(),
            url: String::new(),
            followers_count: 41_929_264,
            following_count: 127,
            tweets_count: 11_902,
            likes_count: 529,
            verified: true,
            profile_image_url: String::new(),
            created_at: String::new(),
            following: None,
            followed_by: None,
        }
    }

    fn opts() -> OutputOptions {
        OutputOptions::new(Some("t".into()))
    }

    #[test]
    fn a_user_list_renders_as_a_table_not_a_json_dump() {
        let data = json!({
            "users": [profile()],
            "page": {"returned": 1, "maxRequested": null, "truncated": false}
        });
        let out = render_human("user_list", &data, &opts());
        assert!(out.contains("@SpaceX"));
        assert!(out.contains("41929264"));
        assert!(!out.contains("profile_image_url"));
    }

    #[test]
    fn an_empty_user_list_says_so() {
        let data =
            json!({"users": [], "page": {"returned": 0, "maxRequested": null, "truncated": false}});
        let out = render_human("user_list", &data, &opts());
        assert_eq!(out, "no users returned");
    }

    #[test]
    fn a_user_list_with_more_pages_says_how_to_get_them() {
        let data = json!({
            "users": [profile()],
            "page": {
                "returned": 1, "maxRequested": 1, "truncated": true,
                "nextCursor": "0|NEXT", "hasMore": true
            }
        });
        let out = render_human("user_list", &data, &opts());
        assert!(out.contains("more available: --cursor 0|NEXT"));
    }
}

#[cfg(test)]
mod user_list_tests_tail {
    use super::*;
    use serde_json::json;

    #[test]
    fn unavailable_users_are_dropped_from_member_lists() {
        // Duplicated-behavior anchor (canonical test lives in
        // user_list_tests): UserUnavailable entries must not become
        // garbage/empty profiles in members output.
        let unavailable = json!({ "__typename": "UserUnavailable" });
        let good = json!({
            "rest_id": "34743251",
            "legacy": { "screen_name": "SpaceX", "name": "SpaceX", "followers_count": 1 }
        });
        let entries = vec![unavailable, good]
            .into_iter()
            .map(|u| {
                json!({
                    "content": {
                        "__typename": "TimelineTimelineItem",
                        "itemContent": {
                            "__typename": "TimelineUser",
                            "user_results": { "result": u }
                        }
                    }
                })
            })
            .collect::<Vec<_>>();
        let payload = json!({
            "data": { "user": { "result": { "timeline": { "timeline": {
                "instructions": [{ "type": "TimelineAddEntries", "entries": entries }]
            }}}}}
        });
        let data = extract_user_list(&payload, Some(3));
        assert_eq!(data["users"].as_array().unwrap().len(), 1);
        assert_eq!(data["users"][0]["screen_name"], "SpaceX");
    }
}

#[cfg(test)]
mod error_suggestion_tests {
    use super::*;

    fn exit6(data: serde_json::Value) -> twr_core::TwrError {
        handler_error(6, &data)
    }

    #[test]
    fn the_handler_message_becomes_the_error_message() {
        let err = exit6(serde_json::json!({"error": "bookmark failed: HTTP 404"}));
        assert_eq!(err.message, "bookmark failed: HTTP 404");
        assert!(matches!(err.code, twr_core::ErrorKind::ContractDrift));
    }

    #[test]
    fn a_handler_suggestion_replaces_the_exit_code_default() {
        let err = exit6(serde_json::json!({"error": "boom", "suggestion": "retry later"}));
        assert_eq!(err.suggestion.as_deref(), Some("retry later"));
    }

    #[test]
    fn without_a_handler_suggestion_the_exit_code_default_stays() {
        let err = exit6(serde_json::json!({"error": "boom"}));
        assert!(err.suggestion.unwrap().contains("doctor --refresh"));
        // `state: unknown` writes carry a suggestion but no error message.
        let err = exit6(serde_json::json!({"state": "unknown", "suggestion": "x"}));
        assert!(err.suggestion.unwrap().contains("doctor --refresh"));
    }

    // Issue #17: the write outcome rides the error envelope.
    #[test]
    fn a_rejected_write_reports_outcome_rejected() {
        let err = exit6(
            serde_json::json!({"error": "write rejected (X code 187)", "outcome": "rejected"}),
        );
        assert_eq!(err.outcome, Some(twr_core::WriteOutcome::Rejected));
    }

    #[test]
    fn an_unknown_write_reports_outcome_unknown_and_is_not_retryable() {
        // Exit 6 (contract drift) is normally retryable — `unknown` must
        // override that: the write may have landed.
        let err =
            exit6(serde_json::json!({"error": "post failed: transport", "outcome": "unknown"}));
        assert_eq!(err.outcome, Some(twr_core::WriteOutcome::Unknown));
        assert!(!err.retryable);
    }

    #[test]
    fn a_state_unknown_payload_implies_outcome_unknown() {
        let err = handler_error(
            1,
            &serde_json::json!({"state": "unknown", "suggestion": twr_core::UNKNOWN_SUGGESTION}),
        );
        assert_eq!(err.outcome, Some(twr_core::WriteOutcome::Unknown));
        assert!(!err.retryable);
    }

    #[test]
    fn a_not_sent_write_reports_outcome_not_sent() {
        let err = handler_error(
            2,
            &serde_json::json!({"error": "policy denied", "outcome": "not_sent"}),
        );
        assert_eq!(err.outcome, Some(twr_core::WriteOutcome::NotSent));
    }

    #[test]
    fn read_failures_carry_no_outcome() {
        let err = exit6(serde_json::json!({"error": "tweet fetch failed: HTTP 500"}));
        assert_eq!(err.outcome, None);
    }

    // Issue #17 outcome rows: stale query id → not_sent, HTTP 500 after
    // send → unknown, other answered statuses → rejected.
    #[test]
    fn http_write_outcomes_classify_by_status() {
        assert_eq!(write_http_outcome(404), "not_sent");
        assert_eq!(write_http_outcome(500), "unknown");
        assert_eq!(write_http_outcome(502), "unknown");
        assert_eq!(write_http_outcome(400), "rejected");
        assert_eq!(write_http_outcome(403), "rejected");
        assert_eq!(write_http_outcome(429), "rejected");
    }
}

#[cfg(test)]
mod impressions_tests {
    use super::*;
    use serde_json::json;
    use std::sync::Mutex;

    /// Mock transport capturing the request for assertions (issue #20:
    /// "tests cover … batching limits, policy/dry-run behavior, duplicate
    /// handling, rate limits, and ambiguous delivery using mocked
    /// transport").
    struct FakeTransport {
        status: u16,
        seen: Mutex<Vec<(String, Vec<u8>)>>,
    }

    #[async_trait::async_trait]
    impl twr_client::HttpTransport for FakeTransport {
        async fn get(
            &self,
            _url: &str,
            _headers: &[(&str, &str)],
        ) -> Result<twr_client::TransportResponse, twr_client::TransportError> {
            Err(twr_client::TransportError::Io("unused".into()))
        }
        async fn post_json(
            &self,
            url: &str,
            _headers: &[(&str, &str)],
            body: &[u8],
        ) -> Result<twr_client::TransportResponse, twr_client::TransportError> {
            self.seen
                .lock()
                .unwrap()
                .push((url.to_string(), body.to_vec()));
            Ok(twr_client::TransportResponse {
                status: self.status,
                body: vec![],
            })
        }
    }

    #[tokio::test]
    async fn impressions_batch_posts_log_form_to_flow_endpoint() {
        let t = FakeTransport {
            status: 200,
            seen: Mutex::new(vec![]),
        };
        let events = vec![json!({"id":"e1","event":"impression","tweet_id":"1"})];
        let refs = [("Content-Type", "application/x-www-form-urlencoded")];
        let r = send_impressions_batch(&t, &refs, &events).await.unwrap();
        assert_eq!(r.status, 200);
        let (url, body) = &t.seen.lock().unwrap()[0];
        assert_eq!(url, IMPRESSIONS_URL);
        let text = String::from_utf8(body.clone()).unwrap();
        assert!(text.starts_with("debug=true&log="));
        assert!(text.contains("impression"));
    }

    #[test]
    fn impressions_http_error_maps_status_to_outcome() {
        let (d, code) = impressions_http_error(500);
        assert_eq!(d["outcome"], "unknown");
        assert_eq!(code, 5);
        let (d, code) = impressions_http_error(404);
        assert_eq!(d["outcome"], "not_sent");
        assert_eq!(code, 6);
        let (d, code) = impressions_http_error(403);
        assert_eq!(d["outcome"], "rejected");
        assert_eq!(code, 77);
    }
}

#[cfg(test)]
mod user_target_tests {
    use super::*;

    #[test]
    fn every_write_that_sends_a_user_id_resolves_its_argument() {
        for cmd in ["follow", "unfollow", "mute", "unmute", "block", "unblock"] {
            assert!(is_user_target_cmd(cmd), "{cmd}");
            assert!(
                engage_op_of(cmd).use_friendships || mute_block_rest_path(cmd).is_some(),
                "{cmd} does not send a user_id"
            );
        }
        for cmd in ["like", "retweet", "bookmark", "pin", "delete"] {
            assert!(!is_user_target_cmd(cmd), "{cmd}");
        }
    }

    #[tokio::test]
    async fn a_numeric_id_is_used_without_a_lookup() {
        let opts = OutputOptions::new(Some("t".into()));
        let config = twr_config::TwrConfig::default();
        let id = resolve_user_id(&opts, &config, " 34743251 ").await;
        assert_eq!(id.unwrap(), "34743251");
    }

    #[tokio::test]
    async fn an_argument_that_is_no_handle_is_a_usage_error() {
        let opts = OutputOptions::new(Some("t".into()));
        let config = twr_config::TwrConfig::default();
        let (data, code) = resolve_user_id(&opts, &config, "@has space")
            .await
            .unwrap_err();
        assert_eq!(code, 2);
        assert!(data["error"]
            .as_str()
            .unwrap()
            .contains("not a user id or screen name"));
    }
}
