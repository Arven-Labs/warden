mod bots;
mod commands;
mod i18n;
mod interactive;

use std::io::{self, IsTerminal, Write};
use std::path::PathBuf;

use clap::{Parser, Subcommand, ValueEnum};
use warden_bootstrap::{bootstrap, Overrides};
use warden_core::model::Message;
use warden_core::orchestrator::Orchestrator;
use warden_core::spend::SpendContext;

#[derive(ValueEnum, Clone, Copy, Debug)]
enum Provider {
    Gemini,
    Openai,
}

impl From<Provider> for warden_bootstrap::Provider {
    fn from(p: Provider) -> Self {
        match p {
            Provider::Gemini => warden_bootstrap::Provider::Gemini,
            Provider::Openai => warden_bootstrap::Provider::Openai,
        }
    }
}

#[derive(Parser, Debug)]
#[command(name = "warden", version, about = "Warden — personal, model-agnostic AI agent")]
struct Cli {
    /// Path to the markdown vault (memory). Overrides the config file; defaults to "vault".
    #[arg(long)]
    vault_path: Option<String>,

    /// Which model provider to talk to. Overrides the config file; defaults to gemini.
    #[arg(long, value_enum)]
    provider: Option<Provider>,

    /// Model name passed to the provider. Overrides the config file; provider-specific default otherwise.
    #[arg(long)]
    model: Option<String>,

    /// Path to the config file (TOML). Defaults to the OS config dir (e.g. ~/.config/warden/config.toml on Linux).
    #[arg(long)]
    config: Option<String>,

    /// Language of the terminal's own text: en or pt-BR. Overrides WARDEN_LANG, the choice saved by /lang and the system locale; defaults to en.
    #[arg(long)]
    lang: Option<String>,

    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand, Debug)]
enum Command {
    /// The Telegram and WhatsApp bots (P117).
    Bots {
        #[command(subcommand)]
        action: bots::BotsCommand,
    },
}

/// Where `interactive::run` persists readline history across sessions — opaque app data, same
/// `dirs::config_dir()` convention as `default_config_path`/`default_conversations_dir` in
/// `warden-bootstrap`.
fn history_path() -> Option<PathBuf> {
    dirs::config_dir().map(|dir| dir.join("warden").join("cli_history.txt"))
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    warden_bootstrap::logging::init_compact();
    let cli = Cli::parse();
    i18n::init(i18n::detect(&i18n::Sources::from_env(cli.lang.clone(), i18n::saved_path().and_then(|path| i18n::load_saved(&path)))));

    // Same path `bootstrap()`/`load_config` resolve internally — kept here too so the interactive
    // REPL's `/models`/`/agents` commands know where to read/write, without `bootstrap()` needing
    // to hand its own resolved path back out.
    let config_path = cli.config.clone().map(PathBuf::from).or_else(warden_bootstrap::default_config_path);
    let vault_path_override = cli.vault_path.clone();

    // A subcommand answers before any model is set up: it needs no key.
    if let Some(Command::Bots { action }) = cli.command {
        return bots::run(action, config_path.as_deref(), &mut io::stdout(), &bots::prompt_password).await;
    }

    // The same build, for the start and for a reload (P54: a pull that brought a new config or an MCP login). Whatever is
    // spent from here on counts as the terminal's (P4's channel scope), in both modes below.
    let build = || async {
        let orchestrator = bootstrap(
            cli.config.as_deref(),
            Overrides { provider: cli.provider.map(Into::into), model: cli.model.clone(), vault_path: cli.vault_path.clone(), ..Default::default() },
            PathBuf::from("vault"),
        )
        .await?;
        anyhow::Ok(orchestrator.with_spend_context(SpendContext::new("cli")))
    };
    let orchestrator = build().await?;

    // Readline-style editing needs a real terminal — piped stdin (scripted use, the process-level
    // tests in tests/cli.rs) falls back to the plain loop below, unchanged from before this
    // module existed.
    if io::stdin().is_terminal() {
        interactive::run(orchestrator, history_path().as_deref(), config_path, vault_path_override, build).await
    } else {
        run_plain(&orchestrator).await
    }
}

/// What `run_plain` does with a line read from piped input (already trimmed).
#[derive(Debug, PartialEq, Eq)]
enum PlainRoute {
    /// Nothing typed: read the next line.
    Skip,
    /// `exit` or `quit`: end the loop.
    Quit,
    /// The line is the 24-word recovery phrase on its own: a fixed warning, never the model, never kept.
    BlockedPhrase,
    /// Anything else: a turn for the model.
    Chat,
}

/// Only the phrase on its own (`commands::is_bare_phrase`, same rule as the REPL's chat) and `/arca restore` with anything after it
/// are held back. This loop has no slash
/// commands (it hands the line to `handle_message`; what that does with a slash is not read here), so a line like
/// `/folder <24 words>` or `/arca rotate resume <24 words>` is not looked at by this function: that is not decided here.
fn classify_plain_line(input: &str) -> PlainRoute {
    if input.is_empty() {
        PlainRoute::Skip
    } else if input == "exit" || input == "quit" {
        PlainRoute::Quit
    } else if commands::is_bare_phrase(input) || commands::is_restore_with_arguments(input) {
        PlainRoute::BlockedPhrase
    } else {
        PlainRoute::Chat
    }
}

async fn run_plain(orchestrator: &Orchestrator) -> anyhow::Result<()> {
    println!("{}\n", tr!("plain.greeting"));

    let stdin = io::stdin();
    let mut history: Vec<Message> = Vec::new();
    loop {
        print!("> ");
        io::stdout().flush()?;

        let mut input = String::new();
        if stdin.read_line(&mut input)? == 0 {
            break;
        }
        let input = input.trim();
        match classify_plain_line(input) {
            PlainRoute::Skip => continue,
            PlainRoute::Quit => break,
            PlainRoute::BlockedPhrase => {
                eprintln!("{}\n", tr!("plain.phrase_blocked"));
                continue;
            }
            PlainRoute::Chat => {}
        }

        match orchestrator.handle_message(&history, input).await {
            Ok(outcome) => {
                println!("{}\n", outcome.content);
                if let Some(usage) = outcome.usage {
                    println!("  ({})\n", tr!("turn.usage", prompt = usage.prompt_tokens, completion = usage.completion_tokens, total = usage.total_tokens));
                }
                history.push(Message::user(input));
                history.push(Message::assistant(outcome.content));
            }
            Err(err) => eprintln!("{}\n", tr!("plain.error", error = format!("{err:#}"))),
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Three real BIP-39 phrases of 24 words: the official vectors of arca-core `recovery.rs` (`VECTORS`), the same ones the tests of
    /// `commands.rs` and `interactive.rs` use. Not only the "zoo" one: a rule that matched just that fixture would pass with it.
    fn real_phrases() -> [String; 3] {
        [
            format!("{} vote", ["zoo"; 23].join(" ")),
            format!("{} art", ["abandon"; 23].join(" ")),
            "legal winner thank year wave sausage worth useful legal winner thank year wave sausage worth useful legal winner thank year wave sausage worth title".to_string(),
        ]
    }

    #[test]
    fn the_phrase_on_its_own_never_reaches_the_model_in_the_plain_loop_whatever_its_case_and_spacing() {
        // (The messages name the phrase by its index: a failing run must not put it in the log.)
        for (index, phrase) in real_phrases().iter().enumerate() {
            for (variant, line) in [phrase.clone(), phrase.to_uppercase(), phrase.replace(' ', "   ")].iter().enumerate() {
                // `run_plain` trims the line before it asks.
                assert!(classify_plain_line(line.trim()) == PlainRoute::BlockedPhrase, "phrase #{index}, variant #{variant} would be sent to the model");
            }
        }
    }

    #[test]
    fn what_is_not_the_phrase_on_its_own_is_still_chat_in_the_plain_loop_and_the_two_ways_out_still_work() {
        let [zoo, _, legal] = real_phrases();
        let wrong_checksum = ["zoo"; 24].join(" ");
        let twenty_three_words = zoo.replacen(" vote", "", 1);
        let phrase_in_a_sentence = format!("my phrase is {legal}");
        for (index, line) in ["hello", "what is a zoo", wrong_checksum.as_str(), twenty_three_words.as_str(), phrase_in_a_sentence.as_str()].iter().enumerate() {
            assert!(classify_plain_line(line) == PlainRoute::Chat, "line #{index} is chat and was held back");
        }
        assert!(classify_plain_line("") == PlainRoute::Skip);
        assert!(classify_plain_line("exit") == PlainRoute::Quit);
        assert!(classify_plain_line("quit") == PlainRoute::Quit);
    }

    /// `/arca restore <words>` typed where there are no slash commands: the line would go to the model with the words in it.
    #[test]
    fn a_restore_line_with_words_never_goes_to_the_model() {
        let [zoo, _, _] = real_phrases();
        for line in [format!("/arca restore {zoo}"), "/arca restore abandon".to_string(), "/ARCA Restore abandon".to_string()] {
            assert!(classify_plain_line(&line) == PlainRoute::BlockedPhrase, "a restore line would be sent to the model");
        }
    }
}
