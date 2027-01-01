//! Local word prediction for the own OSK surface
//! (replication spec 3.8, decision D2). Everything is
//! on-device: an embedded frequency list plus a learned
//! history file. Nothing is sent anywhere, and the daemon
//! never feeds this module from password-purpose fields.

use std::collections::HashMap;
use std::path::PathBuf;

/// The embedded starter vocabulary, most frequent first
/// (a compact top-~350 English list; the learned history
/// personalises ranking beyond it).
const WORDS: &str = "\
the of and a to in is you that it he was for on are as with his they i \
at be this have from or one had by word but not what all were we when your can said \
there use an each which she do how their if will up other about out many then them these so \
some her would make like him into time has look two more write go see number no way could people \
my than first water been call who oil its now find long down day did get come made may part \
over new sound take only little work know place year live me back give most very after thing our \
just name good sentence man think say great where help through much before line right too mean old any same tell \
boy follow came want show also around form three small set put end does another well large must big even such because \
turn here why ask went men read need land different home us move try kind hand picture again change off animal house point \
mother world near build self earth father any new work part take get place made live where after back little only round \
man year came show every good me give our under name very through just form sentence great think say help low line differ before cause \
much mean behind move right boy old too same she all there when up use your how said an each she which their time \
if will way many then them write would like so these her long make thing see him two more day could go come did number sound \
no most people my over know water than call first who may down side been now find head stand own page should country found \
answer school grow study still learn plant cover food sun four between state keep eye never last let thought city tree cross \
farm hard start might story saw far sea draw left late run don't while press close night real life few north \
book carry took science eat room friend began idea fish mountain stop once base hear horse cut sure watch color face wood \
main enough plain girl usual young ready above ever red list though feel talk bird soon body dog family direct pose leave song \
measure door product black short numeral class wind question happen complete ship area half rock order fire south problem piece told knew pass \
since top whole king space heard best hour better true during hundred five remember step early hold west ground interest reach fast verb sing listen \
six table travel less morning ten simple several vowel toward war lay against pattern slow center love person money serve appear road map rain \
rule govern pull cold notice voice unit power town fine certain fly fall lead cry dark machine note wait plan figure star box noun \
field rest correct able oh quickly person became produce fact street inch multiply nothing course stay wheel full force blue object decide surface deep \
moon island foot system busy test record boat common gold possible plane stead dry wonder laugh thousand ago ran check game shape equate hot \
miss brought heat snow tire bring yes distant fill east paint language among grand ball yet wave drop heart am present heavy dance engine \
position arm wide sail material size vary settle speak weight general ice matter circle pair include divide syllable felt perhaps pick sudden count square \
reason length represent art subject region energy hunt probable bed brother egg ride cell believe fraction forest human since proof pulled draw yard warm \
common end another become basic knew bright sent meant chart success segment alike experience spread function element fraction ten speed enter tied send value dust tell \
lost key brown wear spoken lie led set toward hundred strong pattern ground cold flow plain human history down early happen stood girl sat area mark felt party chance \
question work window perfect clear remember valley cent ocean fish string note suffix wall wild pick ride meant win dream care feed tool total science certain basic \
smell valley nor double seat continue block chart hat sell success company subtract figure particular deal swim term opposite wife shoe shoulder spread arrive camp invent \
cotton born determined produce nine poem cry element beauty past supply weekend save strong settle simple past lie listen wind rock space fast weather mouth solve \
clear suffix support segment experiment grass suffix";

/// The learned history: word -> use count, loaded from and
/// saved to `history_path()`. Best-effort: any I/O failure
/// just means no personalisation.
#[derive(Debug, Default)]
pub struct History {
    counts: HashMap<String, u32>,
}

pub fn history_path() -> PathBuf {
    let base = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .map(|h| PathBuf::from(h).join(".local/share"))
        })
        .unwrap_or_else(|| PathBuf::from(".local/share"));
    base.join("tongs").join("osk-history.txt")
}

impl History {
    pub fn load() -> History {
        Self::load_from(&history_path())
    }

    pub fn load_from(path: &std::path::Path) -> History {
        let mut counts = HashMap::new();
        if let Ok(text) = std::fs::read_to_string(path) {
            for line in text.lines() {
                if let Some((count, word)) = line.split_once(' ') {
                    if let Ok(n) = count.parse::<u32>() {
                        counts.insert(word.to_string(), n);
                    }
                }
            }
        }
        History { counts }
    }

    pub fn save(&self) {
        self.save_to(&history_path());
    }

    pub fn save_to(&self, path: &std::path::Path) {
        let mut rows: Vec<(&String, &u32)> = self.counts.iter().collect();
        rows.sort_by(|a, b| b.1.cmp(a.1).then(a.0.cmp(b.0)));
        rows.truncate(5000);
        let mut text = String::new();
        for (word, n) in rows {
            text.push_str(&format!("{n} {word}\n"));
        }
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::write(path, text);
    }

    /// Record one use of `word` (lowercased, letters only,
    /// 2..=24 chars — anything else is not a word worth
    /// learning).
    pub fn learn(&mut self, word: &str) {
        let w: String = word
            .chars()
            .filter(|c| c.is_alphabetic())
            .collect::<String>()
            .to_lowercase();
        if w.chars().count() < 2 || w.chars().count() > 24 {
            return;
        }
        *self.counts.entry(w).or_insert(0) += 1;
    }

    pub fn count(&self, word: &str) -> u32 {
        self.counts.get(word).copied().unwrap_or(0)
    }
}

/// Up to `limit` completions for `prefix`: learned words
/// first (most used first), then the embedded list in
/// frequency order. An exact match for the prefix itself is
/// not offered back. Empty prefix -> no candidates (the bar
/// stays empty rather than guessing).
pub fn candidates(prefix: &str, history: &History, limit: usize) -> Vec<String> {
    if prefix.is_empty() || limit == 0 {
        return Vec::new();
    }
    let p = prefix.to_lowercase();
    let mut out: Vec<String> = Vec::new();
    let mut learned: Vec<(&String, &u32)> = history
        .counts
        .iter()
        .filter(|(w, _)| w.starts_with(&p) && **w != p)
        .collect();
    learned.sort_by(|a, b| b.1.cmp(a.1).then(a.0.cmp(b.0)));
    for (w, _) in learned {
        if out.len() >= limit {
            return out;
        }
        out.push(w.clone());
    }
    for w in WORDS.split_whitespace() {
        if out.len() >= limit {
            break;
        }
        if w.starts_with(&p) && w != p && !out.iter().any(|o| o == w) {
            out.push(w.to_string());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_words_rank_first() {
        let mut h = History::default();
        h.learn("zebra");
        h.learn("zebra");
        h.learn("zenith");
        let c = candidates("ze", &h, 3);
        assert_eq!(c[0], "zebra");
        assert_eq!(c[1], "zenith");
    }

    #[test]
    fn embedded_list_completes_common_prefixes() {
        let h = History::default();
        let c = candidates("th", &h, 3);
        assert_eq!(c[0], "the");
        assert!(c.contains(&"that".to_string()) || c.contains(&"they".to_string()));
    }

    #[test]
    fn empty_prefix_and_exact_match_offer_nothing() {
        let h = History::default();
        assert!(candidates("", &h, 3).is_empty());
        assert!(!candidates("the", &h, 5).contains(&"the".to_string()));
    }

    #[test]
    fn learn_filters_non_words() {
        let mut h = History::default();
        h.learn("a");
        h.learn("x9");
        h.learn("Hello!");
        assert_eq!(h.count("a"), 0);
        assert_eq!(h.count("x"), 0);
        assert_eq!(h.count("hello"), 1);
    }

    #[test]
    fn history_round_trips_through_a_file() {
        let dir = std::env::temp_dir().join(format!("tongs-predict-{}", std::process::id()));
        let path = dir.join("h.txt");
        let mut h = History::default();
        h.learn("niello");
        h.learn("niello");
        h.save_to(&path);
        let h2 = History::load_from(&path);
        assert_eq!(h2.count("niello"), 2);
        let _ = std::fs::remove_dir_all(dir);
    }
}
