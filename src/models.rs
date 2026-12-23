//! Model tiers: a small fast model, a balanced one and the big 30B, picked per job.
//! The owner chooses the models and the mode here; the agent can neither read
//! nor change this file's contents through its tools (`data/` is protected).

use std::{fs, path::Path, sync::LazyLock};

use anyhow::{Context, Result, bail};
use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::{config::Config, model::ChatClient};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Tier {
    Fast,
    Balanced,
    Deep,
}

impl Tier {
    pub fn name(self) -> &'static str {
        match self {
            Tier::Fast => "fast",
            Tier::Balanced => "balanced",
            Tier::Deep => "deep",
        }
    }

    /// Tiers to try, nearest first, when the wanted model is not installed.
    fn fallbacks(self) -> [Tier; 3] {
        match self {
            Tier::Fast => [Tier::Fast, Tier::Balanced, Tier::Deep],
            Tier::Balanced => [Tier::Balanced, Tier::Fast, Tier::Deep],
            Tier::Deep => [Tier::Deep, Tier::Balanced, Tier::Fast],
        }
    }
}

/// A model Kuldur can suggest. All are abliterated builds.
pub struct Suggestion {
    pub name: &'static str,
    pub tier: Tier,
    pub gigabytes: f64,
    /// Mixture-of-experts models only touch a few billion weights per token,
    /// so they run from memory-mapped RAM far faster than their size suggests.
    pub moe: bool,
    pub note: &'static str,
}

pub const SUGGESTIONS: &[Suggestion] = &[
    Suggestion {
        name: "huihui_ai/qwen3-abliterated:4b",
        tier: Tier::Fast,
        gigabytes: 2.5,
        moe: false,
        note: "Instant answers and simple questions. Not tested here yet; tool use may be less reliable.",
    },
    Suggestion {
        name: "huihui_ai/qwen3-abliterated:8b",
        tier: Tier::Balanced,
        gigabytes: 5.0,
        moe: false,
        note: "Everyday work and tool use. Measured on this laptop: about 48 tokens a second, 5 of 5 tool calls correct.",
    },
    Suggestion {
        name: "huihui_ai/qwen3-abliterated:14b",
        tier: Tier::Balanced,
        gigabytes: 9.0,
        moe: false,
        note: "Between the 8B and the 30B. Too big for an 8 GB graphics card, so part of it runs on the processor.",
    },
    Suggestion {
        name: "huihui_ai/qwen3-coder-abliterated:30b",
        tier: Tier::Deep,
        gigabytes: 18.0,
        moe: true,
        note: "Hard coding and long tasks. Passed 6 of 6 coding tests; slow on this laptop (7 to 9 tokens a second).",
    },
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Prefs {
    /// "auto" or one of the tier names.
    pub mode: String,
    pub fast: String,
    pub balanced: String,
    pub deep: String,
}

impl Prefs {
    pub fn defaults(config: &Config) -> Self {
        Self {
            mode: "auto".into(),
            fast: SUGGESTIONS[0].name.into(),
            balanced: SUGGESTIONS[1].name.into(),
            deep: config.coder_model.clone(),
        }
    }

    pub fn load(root: &Path, config: &Config) -> Self {
        let defaults = Self::defaults(config);
        fs::read_to_string(file(root))
            .ok()
            .and_then(|text| serde_json::from_str::<Prefs>(&text).ok())
            .filter(|p| p.check().is_ok())
            .unwrap_or(defaults)
    }

    pub fn check(&self) -> Result<()> {
        if self.mode != "auto" && !matches!(self.mode.as_str(), "fast" | "balanced" | "deep") {
            bail!("mode must be auto, fast, balanced or deep");
        }
        for name in [&self.fast, &self.balanced, &self.deep] {
            valid_name(name)?;
        }
        Ok(())
    }

    pub fn save(&self, root: &Path) -> Result<()> {
        self.check()?;
        let path = file(root);
        fs::create_dir_all(path.parent().context("no data folder")?)?;
        let temp = path.with_extension("json.part");
        fs::write(&temp, serde_json::to_vec_pretty(self)?)?;
        fs::rename(&temp, &path).context("could not save the model choices")
    }

    pub fn model(&self, tier: Tier) -> &str {
        match tier {
            Tier::Fast => &self.fast,
            Tier::Balanced => &self.balanced,
            Tier::Deep => &self.deep,
        }
    }

    /// The tier for this message: the owner's fixed choice, or a guess from the text.
    pub fn tier_for(&self, text: &str, requested: Option<&str>) -> Tier {
        match requested.unwrap_or(&self.mode) {
            "fast" => Tier::Fast,
            "balanced" => Tier::Balanced,
            "deep" => Tier::Deep,
            _ => classify(text),
        }
    }

    /// The model for this message. In auto mode a model that is already loaded
    /// and good enough is kept, because every switch costs a reload.
    pub fn choose(
        &self,
        text: &str,
        requested: Option<&str>,
        installed: Option<&[String]>,
        loaded: &[String],
    ) -> (Tier, String) {
        let wanted = self.tier_for(text, requested);
        let automatic = !matches!(
            requested.unwrap_or(&self.mode),
            "fast" | "balanced" | "deep"
        );
        // Any model can answer small talk. Use the everyday one, which the next
        // message will probably need, unless the small one is loaded already.
        if automatic && wanted == Tier::Fast && !crate::setup::has_model(loaded, &self.fast) {
            let (tier, name) = self.resolve(Tier::Balanced, installed);
            if tier == Tier::Balanced {
                return (tier, name);
            }
        }
        self.resolve(wanted, installed)
    }

    /// The model to use for `tier`. With a list of installed models, a missing
    /// one is replaced by the nearest installed tier; without it (Ollama not
    /// answering) the requested name is returned and the normal error follows.
    pub fn resolve(&self, tier: Tier, installed: Option<&[String]>) -> (Tier, String) {
        let Some(installed) = installed else {
            return (tier, self.model(tier).to_string());
        };
        for candidate in tier.fallbacks() {
            if crate::setup::has_model(installed, self.model(candidate)) {
                return (candidate, self.model(candidate).to_string());
            }
        }
        (tier, self.model(tier).to_string())
    }
}

/// Which model to load before the first message, if any. Deep is never loaded
/// unasked, and nothing happens while one of the chat models is in memory.
fn warm_target(prefs: &Prefs, installed: &[String], loaded: &[String]) -> Option<String> {
    let chat_models = [&prefs.fast, &prefs.balanced, &prefs.deep];
    if chat_models.iter().any(|m| crate::setup::has_model(loaded, m)) {
        return None;
    }
    let wanted = match prefs.mode.as_str() {
        "auto" => Tier::Balanced,
        _ => prefs.tier_for("", None),
    };
    let (tier, name) = prefs.resolve(wanted, Some(installed));
    (tier != Tier::Deep && name != prefs.deep && crate::setup::has_model(installed, &name))
        .then_some(name)
}

/// Get the everyday model ready. Called when the app starts and a chat opens;
/// returns at once when there is nothing to do.
pub async fn warm(config: &Config, root: &Path, client: &dyn ChatClient, desktop: bool) {
    static WARMING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    if config.backend != "ollama" {
        return;
    }
    let Ok(_only_one) = WARMING.try_lock() else {
        return;
    };
    let Some(installed) = crate::setup::installed_models(&config.ollama_host).await else {
        return;
    };
    let loaded = crate::system::loaded_names(&config.ollama_host).await;
    let prefs = Prefs::load(root, config);
    if let Some(name) = warm_target(&prefs, &installed, &loaded) {
        let (system, tools) = crate::agent::prompt_prefix(config, desktop);
        // A failure here is not worth a message: the first chat reports it.
        let _ = client
            .warm(&[system], &tools, &format!("model:{name}"))
            .await;
    }
}

fn file(root: &Path) -> std::path::PathBuf {
    root.join("data").join("models.json")
}

/// Model names go to Ollama and into URLs, so keep them to the usual characters.
pub fn valid_name(name: &str) -> Result<()> {
    let ok = !name.is_empty()
        && name.len() <= 120
        && !name.starts_with(['-', '/', '.', ':'])
        && !name.contains("..")
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '/' | ':'));
    if !ok {
        bail!("that is not a valid model name");
    }
    Ok(())
}

/// Clearly hard coding: a building verb together with a hard subject. Deep is
/// 18 GB and about 6 times slower than Balanced here, so one word is not enough.
static HARD_CODING: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?isx)
        \b(?:implement|write|build|create|design|debug|fix|optimi[sz]e|refactor|rewrite|port|migrate)\b
        .{0,80}
        \b(?:compiler|parser|interpreter|algorithm|race\s+condition|deadlock|concurren\w*|multi-?thread\w*
          |lock-free|scheduler|memory\s+leak|type\s+checker|virtual\s+machine|database\s+engine
          |(?:whole|entire)\s+(?:codebase|project|app|application|repo|repository|module|program)
          |codebase|architecture)\b",
    )
    .unwrap()
});

const TOOL_WORDS: &[&str] = &[
    "run ", "open ", "search", "browse", "download", "create", "list ", "git ", "install",
    "delete", "move ", "rename", "terminal", "command", "folder", "file", "code", "script",
    "write", "build", "fix", "test", "debug", "implement", "refactor", "analy", "website",
    "latest", "news", "look up", "find ", "http", "```",
];

/// Guess how much model a message needs. Deliberately simple and predictable.
/// Fast means "any model will do"; Balanced is the default for real work.
pub fn classify(text: &str) -> Tier {
    if HARD_CODING.is_match(text) {
        return Tier::Deep;
    }
    let lower = text.to_lowercase();
    if text.chars().count() > 200 || TOOL_WORDS.iter().any(|w| lower.contains(w)) {
        return Tier::Balanced;
    }
    Tier::Fast
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Fit {
    /// Runs on the graphics card or in fast unified memory.
    Fast,
    /// Runs, but mostly from system memory.
    Slow,
    TooBig,
}

/// How a model of this size is likely to run on this machine.
pub fn fit(s: &Suggestion, ram: u64, vram: Option<u64>, unified: bool) -> Fit {
    const GIB: f64 = 1_073_741_824.0;
    let ram = ram as f64 / GIB;
    if unified {
        return if s.gigabytes <= ram * 0.6 {
            Fit::Fast
        } else if s.moe && s.gigabytes <= ram * 1.2 {
            Fit::Slow
        } else {
            Fit::TooBig
        };
    }
    if let Some(vram) = vram
        && s.gigabytes * 1.15 + 0.8 <= vram as f64 / GIB
    {
        return Fit::Fast;
    }
    if (s.moe && s.gigabytes <= ram * 1.3) || s.gigabytes * 1.1 <= ram * 0.7 {
        Fit::Slow
    } else {
        Fit::TooBig
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn prefs() -> Prefs {
        Prefs {
            mode: "auto".into(),
            fast: "f".into(),
            balanced: "b".into(),
            deep: "d".into(),
        }
    }

    #[test]
    fn jobs_are_sorted_by_how_much_model_they_need() {
        assert_eq!(classify("what is the capital of Peru?"), Tier::Fast);
        assert_eq!(classify("create a folder called notes"), Tier::Balanced);
        // Were Deep; the 8B handles them about 6 times faster.
        for everyday in [
            "refactor this module",
            "see ```fn main() {}```",
            "analyze this spreadsheet",
            "is this website's security good?",
            "build a landing page",
            "write a script that renames my photos",
            "debug this test",
        ] {
            assert_eq!(classify(everyday), Tier::Balanced, "{everyday}");
        }
        assert_eq!(classify("Write a parser for this grammar"), Tier::Deep);
        assert_eq!(classify("refactor the entire codebase to async"), Tier::Deep);
        assert_eq!(classify("Fix the race condition in the queue"), Tier::Deep);
        assert_eq!(classify("what is a compiler?"), Tier::Fast);
        assert_eq!(classify(&"hello ".repeat(100)), Tier::Balanced);
    }

    #[test]
    fn the_owner_can_fix_a_tier_for_everything() {
        let mut p = prefs();
        assert_eq!(p.tier_for("hi", None), Tier::Fast);
        assert_eq!(p.tier_for("hi", Some("deep")), Tier::Deep);
        p.mode = "balanced".into();
        assert_eq!(p.tier_for("refactor everything", None), Tier::Balanced);
    }

    #[test]
    fn a_loaded_model_is_kept_when_it_is_good_enough() {
        let p = prefs();
        let all = ["f", "b", "d"].map(String::from);
        let name = |text: &str, asked: Option<&str>, loaded: &[&str]| {
            let loaded: Vec<String> = loaded.iter().map(|s| s.to_string()).collect();
            p.choose(text, asked, Some(&all), &loaded).1
        };
        assert_eq!(name("hi", None, &[]), "b");
        assert_eq!(name("hi", None, &["b"]), "b");
        assert_eq!(name("hi", None, &["f"]), "f");
        assert_eq!(name("run the tests", None, &["f"]), "b");
        assert_eq!(name("run the tests", None, &["d"]), "b");
        assert_eq!(name("write a compiler", None, &["b"]), "d");
        assert_eq!(name("hi", Some("fast"), &["b"]), "f");
        assert_eq!(name("hi", Some("deep"), &["b"]), "d");
    }

    #[test]
    fn warming_never_loads_deep_or_replaces_a_loaded_model() {
        let mut p = prefs();
        let list = |names: &[&str]| names.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(warm_target(&p, &list(&["f", "b", "d"]), &[]), Some("b".into()));
        assert_eq!(warm_target(&p, &list(&["f", "d"]), &[]), Some("f".into()));
        assert_eq!(warm_target(&p, &list(&["d"]), &[]), None);
        assert_eq!(warm_target(&p, &[], &[]), None);
        assert_eq!(warm_target(&p, &list(&["f", "b"]), &list(&["f"])), None);
        p.mode = "fast".into();
        assert_eq!(warm_target(&p, &list(&["f", "b"]), &[]), Some("f".into()));
        p.mode = "deep".into();
        assert_eq!(warm_target(&p, &list(&["f", "b", "d"]), &[]), None);
    }

    #[test]
    fn missing_models_fall_back_to_the_nearest_installed_one() {
        let p = prefs();
        let have = vec!["d".to_string()];
        assert_eq!(p.resolve(Tier::Fast, Some(&have)), (Tier::Deep, "d".into()));
        let have = vec!["b".to_string(), "d".to_string()];
        assert_eq!(p.resolve(Tier::Fast, Some(&have)), (Tier::Balanced, "b".into()));
        assert_eq!(p.resolve(Tier::Deep, Some(&have)), (Tier::Deep, "d".into()));
        assert_eq!(p.resolve(Tier::Fast, None), (Tier::Fast, "f".into()));
        assert_eq!(p.resolve(Tier::Fast, Some(&[])), (Tier::Fast, "f".into()));
    }

    #[test]
    fn names_and_modes_are_validated_and_saved() {
        assert!(valid_name("huihui_ai/qwen3-abliterated:8b").is_ok());
        for bad in ["", "-x", "a b", "a/../b", "a;rm", "../x", "a\nb"] {
            assert!(valid_name(bad).is_err(), "{bad:?}");
        }
        let dir = tempfile::tempdir().unwrap();
        let config = Config::load(None).unwrap();
        let mut p = Prefs::defaults(&config);
        p.mode = "deep".into();
        p.save(dir.path()).unwrap();
        assert_eq!(Prefs::load(dir.path(), &config), p);
        p.mode = "weird".into();
        assert!(p.save(dir.path()).is_err());
    }

    #[test]
    fn fit_matches_this_laptop_and_the_mac() {
        const GIB: u64 = 1_073_741_824;
        let [fast, balanced, mid, deep] = [0, 1, 2, 3].map(|i| &SUGGESTIONS[i]);
        // 16 GB RAM, 8 GB graphics card
        assert_eq!(fit(fast, 16 * GIB, Some(8 * GIB), false), Fit::Fast);
        assert_eq!(fit(balanced, 16 * GIB, Some(8 * GIB), false), Fit::Fast);
        assert_eq!(fit(mid, 16 * GIB, Some(8 * GIB), false), Fit::Slow);
        assert_eq!(fit(deep, 16 * GIB, Some(8 * GIB), false), Fit::Slow);
        // Mac mini M4, 16 GB unified
        assert_eq!(fit(balanced, 16 * GIB, None, true), Fit::Fast);
        assert_eq!(fit(deep, 16 * GIB, None, true), Fit::Slow);
        // an 8 GB machine cannot hold the 30B
        assert_eq!(fit(deep, 8 * GIB, None, false), Fit::TooBig);
    }
}
