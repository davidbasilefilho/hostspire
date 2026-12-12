//! The games installed on this machine, from the manifests of Steam and the Epic Games Launcher.
//!
//! Steam keeps its libraries in `steamapps/libraryfolders.vdf` and one `appmanifest_<id>.acf`
//! per installed game; the Epic Games Launcher keeps one `*.item` JSON file per game. The
//! parsers take text, so fixtures test them on any system; [`GameLibrary::load`] reads the
//! files.

use std::collections::HashMap;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use hostspire_platform::GameRoots;
use serde::Deserialize;

/// The most manifests read from one library, so that a damaged folder cannot cost much.
const MAX_MANIFESTS: usize = 4096;
/// The largest manifest read, in bytes.
const MAX_MANIFEST_BYTES: u64 = 1 << 20;
/// How deeply Steam's text format may nest before the file is refused.
const MAX_DEPTH: usize = 16;

/// A path in the form used to compare paths: lowercase, `/` as separator, no trailing separator
/// and no verbatim prefix (`\\?\`).
pub(in crate::collect) fn normalise(path: &str) -> String {
    let mut text = path.replace('\\', "/");
    if let Some(rest) = text.strip_prefix("//?/") {
        text = rest.to_owned();
    }
    while text.len() > 1 && text.ends_with('/') {
        text.pop();
    }
    text.to_lowercase()
}

/// Where a game was installed from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Store {
    /// Steam.
    Steam,
    /// The Epic Games Launcher.
    Epic,
}

impl Store {
    /// The name that begins the key of a game of this store.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Store::Steam => "steam",
            Store::Epic => "epic",
        }
    }
}

/// An installed game.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Game {
    /// The store it came from.
    pub store: Store,
    /// The store's own identifier of the game: the Steam app id or the Epic app name.
    pub id: String,
    /// The name the store shows.
    pub name: String,
    /// The install folder, as [`normalise`] writes it.
    folder: String,
}

impl Game {
    /// A game installed in `folder`.
    #[must_use]
    pub fn new(store: Store, id: &str, name: &str, folder: &str) -> Game {
        Game {
            store,
            id: id.to_owned(),
            name: name.to_owned(),
            folder: normalise(folder),
        }
    }

    /// The identity of the game, the same whichever folder or library holds it and whichever
    /// version is installed: `steam:<app id>` or `epic:<app name>`.
    #[must_use]
    pub fn key(&self) -> String {
        format!("{}:{}", self.store.name(), self.id)
    }
}

/// The games found on the machine, and what could not be read.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GameLibrary {
    games: Vec<Game>,
    /// Install folder to position in `games`, so that finding the game of a path takes one
    /// lookup for each folder above it, not a pass over every game.
    by_folder: HashMap<String, usize>,
}

/// The result of reading the game stores.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LoadedGames {
    /// The games that were read.
    pub library: GameLibrary,
    /// The stores that could not be read, as `(store, reason)`. A store that is not installed is
    /// listed too, with that reason.
    pub problems: Vec<(&'static str, String)>,
}

impl GameLibrary {
    /// A library of `games`.
    #[must_use]
    pub fn new(games: Vec<Game>) -> GameLibrary {
        let mut by_folder = HashMap::new();
        for (position, game) in games.iter().enumerate() {
            by_folder.entry(game.folder.clone()).or_insert(position);
        }
        GameLibrary { games, by_folder }
    }

    /// The games, in the order they were read.
    #[must_use]
    pub fn games(&self) -> &[Game] {
        &self.games
    }

    /// The game whose install folder holds `path`. When folders nest, the innermost wins.
    #[must_use]
    pub fn find(&self, path: &Path) -> Option<&Game> {
        self.find_index(path).map(|position| &self.games[position])
    }

    /// The position in [`games`](GameLibrary::games) of the game whose install folder holds `path`.
    #[must_use]
    pub fn find_index(&self, path: &Path) -> Option<usize> {
        let wanted = normalise(&path.to_string_lossy());
        let mut end = wanted.len();
        while let Some(slash) = wanted[..end].rfind('/') {
            if let Some(position) = self.by_folder.get(&wanted[..slash]) {
                return Some(*position);
            }
            end = slash;
        }
        None
    }

    /// Reads Steam and Epic from the folders `roots` names. A store that cannot be read is
    /// listed in [`LoadedGames::problems`] and does not stop the other.
    #[must_use]
    pub fn load(roots: &GameRoots) -> LoadedGames {
        let mut games = Vec::new();
        let mut problems = Vec::new();
        match &roots.steam {
            Some(steam) => {
                if let Err(reason) = load_steam(steam, &mut games) {
                    problems.push(("steam", reason));
                }
            }
            None => problems.push(("steam", "Steam is not installed".to_owned())),
        }
        match &roots.epic_manifests {
            Some(folder) => {
                if let Err(reason) = load_epic(folder, &mut games) {
                    problems.push(("epic", reason));
                }
            }
            None => problems.push((
                "epic",
                "the Epic Games Launcher is not installed".to_owned(),
            )),
        }
        LoadedGames {
            library: GameLibrary::new(games),
            problems,
        }
    }
}

fn read_small(path: &Path) -> Result<String, String> {
    let file = fs::File::open(path).map_err(|error| error.to_string())?;
    let mut text = String::new();
    file.take(MAX_MANIFEST_BYTES)
        .read_to_string(&mut text)
        .map_err(|error| error.to_string())?;
    Ok(text)
}

fn load_steam(steam: &Path, games: &mut Vec<Game>) -> Result<(), String> {
    let apps = steam.join("steamapps");
    let mut libraries = vec![steam.to_path_buf()];
    let mut unreadable = 0_usize;
    // Without the list the library inside the Steam folder is still read.
    let listing = read_small(&apps.join("libraryfolders.vdf")).unwrap_or_else(|_| {
        unreadable += 1;
        String::new()
    });
    for path in library_paths(&listing) {
        let path = PathBuf::from(path);
        if !libraries
            .iter()
            .any(|known| normalise(&known.to_string_lossy()) == normalise(&path.to_string_lossy()))
        {
            libraries.push(path);
        }
    }
    for library in libraries {
        let steamapps = library.join("steamapps");
        let Ok(entries) = fs::read_dir(&steamapps) else {
            unreadable += 1;
            continue;
        };
        for entry in entries.flatten().take(MAX_MANIFESTS) {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if !(name.starts_with("appmanifest_") && name.ends_with(".acf")) {
                continue;
            }
            match read_small(&entry.path()).map(|text| app_manifest(&text)) {
                Ok(Some(app)) => games.push(Game::new(
                    Store::Steam,
                    &app.app_id,
                    &app.name,
                    &steamapps
                        .join("common")
                        .join(&app.install_dir)
                        .to_string_lossy(),
                )),
                Ok(None) | Err(_) => unreadable += 1,
            }
        }
    }
    if unreadable > 0 && games.is_empty() {
        return Err(format!(
            "{unreadable} Steam manifests or libraries could not be read"
        ));
    }
    Ok(())
}

fn load_epic(folder: &Path, games: &mut Vec<Game>) -> Result<(), String> {
    let entries = fs::read_dir(folder).map_err(|error| error.to_string())?;
    for entry in entries.flatten().take(MAX_MANIFESTS) {
        if entry
            .path()
            .extension()
            .is_none_or(|extension| extension != "item")
        {
            continue;
        }
        if let Ok(text) = read_small(&entry.path())
            && let Some(app) = epic_manifest(&text)
        {
            games.push(Game::new(
                Store::Epic,
                &app.app_name,
                &app.display_name,
                &app.install_location,
            ));
        }
    }
    Ok(())
}

/// A Steam app manifest, reduced to what identifies the game.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::collect) struct SteamApp {
    pub(in crate::collect) app_id: String,
    pub(in crate::collect) name: String,
    pub(in crate::collect) install_dir: String,
}

/// An Epic manifest, reduced to what identifies the game.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::collect) struct EpicApp {
    pub(in crate::collect) app_name: String,
    pub(in crate::collect) display_name: String,
    pub(in crate::collect) install_location: String,
}

#[derive(Deserialize)]
struct EpicItem {
    #[serde(rename = "AppName")]
    app_name: Option<String>,
    #[serde(rename = "DisplayName")]
    display_name: Option<String>,
    #[serde(rename = "InstallLocation")]
    install_location: Option<String>,
}

/// Reads an Epic `*.item` manifest. A manifest without a name or an install folder is not a
/// game this module can place.
pub(in crate::collect) fn epic_manifest(text: &str) -> Option<EpicApp> {
    let item: EpicItem = serde_json::from_str(text).ok()?;
    let app_name = item.app_name.filter(|name| !name.is_empty())?;
    let install_location = item.install_location.filter(|folder| !folder.is_empty())?;
    Some(EpicApp {
        display_name: item
            .display_name
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| app_name.clone()),
        app_name,
        install_location,
    })
}

/// Reads an `appmanifest_<id>.acf`: the app id, the name and the folder under `steamapps/common`.
pub(in crate::collect) fn app_manifest(text: &str) -> Option<SteamApp> {
    let root = Vdf::parse(text)?;
    let state = root.get("AppState")?;
    let app_id = state.get("appid")?.text()?.to_owned();
    let install_dir = state.get("installdir")?.text()?.to_owned();
    // Steam writes names for the person; a manifest without one still identifies the game.
    let name = state
        .get("name")
        .and_then(Vdf::text)
        .filter(|name| !name.is_empty())
        .unwrap_or(&install_dir)
        .to_owned();
    (!app_id.is_empty() && !install_dir.is_empty()).then_some(SteamApp {
        app_id,
        name,
        install_dir,
    })
}

/// Reads the library folders of `libraryfolders.vdf`, both the format with a block for each
/// library and the older one with a path for each number.
pub(in crate::collect) fn library_paths(text: &str) -> Vec<String> {
    let Some(root) = Vdf::parse(text) else {
        return Vec::new();
    };
    let Some(Vdf::Map(folders)) = root.get("libraryfolders") else {
        return Vec::new();
    };
    folders
        .iter()
        .filter_map(|(key, value)| match value {
            Vdf::Map(_) => value.get("path").and_then(Vdf::text).map(str::to_owned),
            Vdf::Text(path) if key.chars().all(|c| c.is_ascii_digit()) => Some(path.clone()),
            Vdf::Text(_) => None,
        })
        .filter(|path| !path.is_empty())
        .collect()
}

/// Steam's text format: quoted keys and values, blocks in braces.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::collect) enum Vdf {
    Text(String),
    Map(Vec<(String, Vdf)>),
}

impl Vdf {
    /// Parses a document; `None` when it is damaged or nests too deeply.
    pub(in crate::collect) fn parse(text: &str) -> Option<Vdf> {
        let mut tokens = Tokens::new(text);
        let mut entries = Vec::new();
        while let Some(token) = tokens.next_token() {
            let Token::Text(key) = token else {
                return None;
            };
            let value = Vdf::value(&mut tokens, 0)?;
            entries.push((key, value));
        }
        Some(Vdf::Map(entries))
    }

    fn value(tokens: &mut Tokens<'_>, depth: usize) -> Option<Vdf> {
        match tokens.next_token()? {
            Token::Text(text) => Some(Vdf::Text(text)),
            Token::Open if depth < MAX_DEPTH => {
                let mut entries = Vec::new();
                loop {
                    match tokens.next_token()? {
                        Token::Close => return Some(Vdf::Map(entries)),
                        Token::Text(key) => {
                            let value = Vdf::value(tokens, depth + 1)?;
                            entries.push((key, value));
                        }
                        Token::Open => return None,
                    }
                }
            }
            Token::Open | Token::Close => None,
        }
    }

    /// The value under `key`, ignoring case, in a block.
    pub(in crate::collect) fn get(&self, key: &str) -> Option<&Vdf> {
        match self {
            Vdf::Map(entries) => entries
                .iter()
                .find(|(name, _)| name.eq_ignore_ascii_case(key))
                .map(|(_, value)| value),
            Vdf::Text(_) => None,
        }
    }

    /// The text of a value that is not a block.
    pub(in crate::collect) fn text(&self) -> Option<&str> {
        match self {
            Vdf::Text(text) => Some(text),
            Vdf::Map(_) => None,
        }
    }
}

enum Token {
    Text(String),
    Open,
    Close,
}

struct Tokens<'a> {
    rest: &'a str,
}

impl<'a> Tokens<'a> {
    fn new(text: &'a str) -> Tokens<'a> {
        Tokens { rest: text }
    }

    fn next_token(&mut self) -> Option<Token> {
        loop {
            self.rest = self.rest.trim_start();
            if let Some(after) = self.rest.strip_prefix("//") {
                self.rest = after.split_once('\n').map_or("", |(_, rest)| rest);
            } else {
                break;
            }
        }
        let first = self.rest.chars().next()?;
        match first {
            '{' => {
                self.rest = &self.rest[1..];
                Some(Token::Open)
            }
            '}' => {
                self.rest = &self.rest[1..];
                Some(Token::Close)
            }
            '"' => {
                let mut text = String::new();
                let mut chars = self.rest[1..].char_indices();
                while let Some((at, c)) = chars.next() {
                    match c {
                        '"' => {
                            self.rest = &self.rest[1 + at + 1..];
                            return Some(Token::Text(text));
                        }
                        '\\' => match chars.next() {
                            Some((_, 'n')) => text.push('\n'),
                            Some((_, 't')) => text.push('\t'),
                            Some((_, other)) => text.push(other),
                            None => break,
                        },
                        other => text.push(other),
                    }
                }
                // An unterminated string ends the document.
                self.rest = "";
                None
            }
            _ => {
                let end = self
                    .rest
                    .find(|c: char| c.is_whitespace() || c == '{' || c == '}' || c == '"')
                    .unwrap_or(self.rest.len());
                let (word, rest) = self.rest.split_at(end);
                self.rest = rest;
                Some(Token::Text(word.to_owned()))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIBRARIES: &str = r#"
"libraryfolders"
{
	"0"
	{
		"path"		"C:\\Games\\Steam"
		"label"		""
		"apps"
		{
			"1000"		"123456"
		}
	}
	"1"
	{
		"path"		"D:\\Library"
	}
}
"#;

    const OLD_LIBRARIES: &str = r#"
"LibraryFolders"
{
	"TimeNextStatsReport"		"1700000000"
	"ContentStatsID"		"-12345"
	"1"		"E:\\SteamLibrary"
}
"#;

    const MANIFEST: &str = r#"
"AppState"
{
	"appid"		"1000"
	"Universe"		"1"
	"name"		"Example Game"
	"StateFlags"		"4"
	"installdir"		"Example Game"
	"LastUpdated"		"1700000000"
}
"#;

    // Mistake caught: library folders read from only the first library, or from only one of the
    // two formats Steam has written, which would leave games on another drive unrecognised.
    #[test]
    fn steam_library_folders_are_read_in_both_formats() {
        assert_eq!(
            library_paths(LIBRARIES),
            vec![r"C:\Games\Steam".to_owned(), r"D:\Library".to_owned()]
        );
        assert_eq!(
            library_paths(OLD_LIBRARIES),
            vec![r"E:\SteamLibrary".to_owned()]
        );
        assert!(library_paths("not a manifest {").is_empty());
    }

    // Mistake caught: a game named after its folder instead of the name in its manifest, or an
    // identity that depends on the folder, which would split the history of a game that moved.
    #[test]
    fn a_manifest_gives_the_name_and_the_identity() {
        let app = app_manifest(MANIFEST).expect("a game");
        assert_eq!(
            app,
            SteamApp {
                app_id: "1000".to_owned(),
                name: "Example Game".to_owned(),
                install_dir: "Example Game".to_owned(),
            }
        );
        let moved = Game::new(
            Store::Steam,
            &app.app_id,
            &app.name,
            "/mnt/other/steamapps/common/Example Game",
        );
        let here = Game::new(
            Store::Steam,
            &app.app_id,
            &app.name,
            "/home/x/steamapps/common/Example Game",
        );
        assert_eq!(moved.key(), here.key());
        assert_eq!(moved.key(), "steam:1000");
        // Without a name the folder names the game; without an id there is no game.
        let nameless = r#""AppState" { "appid" "1000" "installdir" "Example Game" }"#;
        assert_eq!(
            app_manifest(nameless).expect("still a game").name,
            "Example Game"
        );
        assert_eq!(app_manifest(&MANIFEST.replace("appid", "other")), None);
    }

    // Mistake caught: Epic games missed because a manifest field was renamed or absent, or a
    // manifest without an install folder placed everywhere.
    #[test]
    fn an_epic_manifest_needs_a_name_and_a_folder() {
        let item = r#"{"FormatVersion":0,"DisplayName":"Another Game","AppName":"Sunflower","InstallLocation":"C:\\Games\\Epic\\Another Game","bIsIncompleteInstall":false}"#;
        let app = epic_manifest(item).expect("a game");
        assert_eq!(app.display_name, "Another Game");
        assert_eq!(app.app_name, "Sunflower");
        assert_eq!(epic_manifest(r#"{"AppName":"x"}"#), None);
        assert_eq!(epic_manifest("{"), None);
        assert_eq!(
            epic_manifest(r#"{"AppName":"x","InstallLocation":"C:\\y"}"#)
                .expect("a game")
                .display_name,
            "x"
        );
    }

    // Mistake caught: a game recognised by a folder whose name merely starts the same, the
    // wrong game when folders nest, or a case-sensitive comparison on a case-insensitive disk.
    #[test]
    fn a_program_belongs_to_the_game_whose_folder_holds_it() {
        let library = GameLibrary::new(vec![
            Game::new(
                Store::Steam,
                "1",
                "Example Game",
                r"C:\Games\Steam\steamapps\common\Example Game",
            ),
            Game::new(
                Store::Steam,
                "2",
                "Example Game 2",
                r"C:\Games\Steam\steamapps\common\Example Game 2",
            ),
            Game::new(
                Store::Epic,
                "tool",
                "Embedded Tool",
                r"C:\Games\Steam\steamapps\common\Example Game\tool",
            ),
        ]);
        let find = |path: &str| library.find(Path::new(path)).map(|game| game.name.clone());
        assert_eq!(
            find(r"c:\games\steam\STEAMAPPS\common\example game\bin\game.exe"),
            Some("Example Game".to_owned())
        );
        assert_eq!(
            find(r"C:\Games\Steam\steamapps\common\Example Game 2\game.exe"),
            Some("Example Game 2".to_owned())
        );
        assert_eq!(
            find(r"C:\Games\Steam\steamapps\common\Example Game\tool\run.exe"),
            Some("Embedded Tool".to_owned())
        );
        assert_eq!(
            find(r"C:\Games\Steam\steamapps\common\Example Gam\game.exe"),
            None
        );
        assert_eq!(find(r"C:\Games\Steam\steam.exe"), None);
    }

    // Mistake caught: the stores read from the real files not working, or one missing store
    // stopping the other.
    #[test]
    #[cfg_attr(miri, ignore)]
    fn the_stores_are_read_from_their_folders_and_a_missing_one_is_explained() {
        let temp = tempfile::tempdir().expect("a folder");
        let steam = temp.path().join("steam");
        let second = temp.path().join("second");
        let apps = steam.join("steamapps");
        fs::create_dir_all(&apps).expect("create");
        fs::create_dir_all(second.join("steamapps")).expect("create");
        let listing = format!(
            "\"libraryfolders\" {{ \"0\" {{ \"path\" \"{}\" }} \"1\" {{ \"path\" \"{}\" }} }}",
            steam.to_string_lossy().replace('\\', "\\\\"),
            second.to_string_lossy().replace('\\', "\\\\")
        );
        fs::write(apps.join("libraryfolders.vdf"), listing).expect("write");
        fs::write(apps.join("appmanifest_1000.acf"), MANIFEST).expect("write");
        fs::write(
            second.join("steamapps").join("appmanifest_2000.acf"),
            MANIFEST
                .replace("1000", "2000")
                .replace("Example Game", "Second Game"),
        )
        .expect("write");
        fs::write(apps.join("appmanifest_bad.acf"), "\"AppState\" {").expect("write");

        let loaded = GameLibrary::load(&GameRoots {
            steam: Some(steam.clone()),
            epic_manifests: None,
        });
        let names: Vec<&str> = loaded
            .library
            .games()
            .iter()
            .map(|g| g.name.as_str())
            .collect();
        assert_eq!(names.len(), 2, "{names:?}");
        assert!(names.contains(&"Example Game") && names.contains(&"Second Game"));
        assert_eq!(
            loaded
                .library
                .find(&steam.join("steamapps/common/Example Game/game.bin"))
                .map(Game::key),
            Some("steam:1000".to_owned())
        );
        assert_eq!(loaded.problems.len(), 1);
        assert_eq!(loaded.problems[0].0, "epic");

        let nothing = GameLibrary::load(&GameRoots::default());
        assert!(nothing.library.games().is_empty());
        assert_eq!(nothing.problems.len(), 2);
    }

    proptest::proptest! {
        // Mistake caught: a damaged or hostile manifest panics the collector or nests deeply
        // enough to overflow its stack.
        #[test]
        #[cfg_attr(miri, ignore)]
        fn damaged_manifests_never_panic(text in "\\PC{0,400}", depth in 0usize..200) {
            let _ = Vdf::parse(&text);
            let _ = app_manifest(&text);
            let _ = library_paths(&text);
            let _ = epic_manifest(&text);
            let nested = format!("{}{}", "\"a\" {".repeat(depth), "}".repeat(depth));
            let _ = Vdf::parse(&nested);
        }
    }
}
