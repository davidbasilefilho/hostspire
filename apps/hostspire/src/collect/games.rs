//! The games installed on this machine, from the manifests of Steam and the Epic Games Launcher and
//! from the list of Legendary, which Heroic installs the games of Epic with on Linux.
//!
//! Steam keeps its libraries in `steamapps/libraryfolders.vdf` and one `appmanifest_<id>.acf`
//! per installed game; the Epic Games Launcher keeps one `*.item` JSON file per game. The
//! parsers take text, so fixtures test them on any system; [`GameLibrary::load`] reads the
//! files.

use std::collections::{BTreeMap, HashMap, HashSet};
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
    /// The stores that were read only in part: a library folder (a drive that is not connected,
    /// a folder being rewritten) or a manifest could not be read, so games of the store may be
    /// missing from [`library`](LoadedGames::library). [`keeping`](LoadedGames::keeping) fills
    /// them in from an earlier reading.
    pub incomplete: Vec<Store>,
}

impl LoadedGames {
    /// The library to use now: what was read, plus the games `previous` knew of in the stores that
    /// were read only in part. A game of a store that was read in full and is no longer there was
    /// uninstalled and is dropped, and a game found again under another folder keeps its new one.
    ///
    /// Without this a drive that is not connected for one reading turns the games on it into
    /// ordinary programs, which splits the history of a game that runs at that moment.
    #[must_use]
    pub fn keeping(self, previous: &GameLibrary) -> GameLibrary {
        let LoadedGames {
            library,
            incomplete,
            ..
        } = self;
        if incomplete.is_empty() {
            return library;
        }
        let mut games = library.games;
        let known: HashSet<String> = games.iter().map(Game::key).collect();
        games.extend(
            previous
                .games
                .iter()
                .filter(|game| incomplete.contains(&game.store) && !known.contains(&game.key()))
                .cloned(),
        );
        GameLibrary::new(games)
    }
}

/// Whether `path` lies in a folder of `steamapps/common` that holds a tool Steam installs to run
/// games, not a game: a compatibility tool such as Proton, or a Steam Linux Runtime. A program
/// that such a tool runs is the game's, wherever it finds the game; the tool itself is never one.
pub(in crate::collect) fn is_steam_tool(path: &Path) -> bool {
    let normal = normalise(&path.to_string_lossy());
    normal
        .split_once("/steamapps/common/")
        .and_then(|(_, below)| below.split('/').next())
        .is_some_and(is_tool_folder)
}

/// Whether `name`, the lowercase name of a folder of `steamapps/common`, is a Steam tool:
/// `Proton 9.0`, `Proton - Experimental`, `Proton Hotfix`, `Proton EasyAntiCheat Runtime`,
/// `SteamLinuxRuntime_sniper` and the like. A game whose name merely begins with `Proton` is not.
fn is_tool_folder(name: &str) -> bool {
    if name.starts_with("steamlinuxruntime") || name.starts_with("steam linux runtime") {
        return true;
    }
    let Some(rest) = name.strip_prefix("proton") else {
        return false;
    };
    let rest = match rest.chars().next() {
        None => return true,
        Some(first) if first.is_ascii_digit() => return true,
        Some(' ' | '-' | '_') => rest.trim_start_matches([' ', '-', '_']),
        Some(_) => return false,
    };
    rest.starts_with(|c: char| c.is_ascii_digit())
        || ["experimental", "hotfix", "easyanticheat", "battleye"]
            .iter()
            .any(|word| rest.starts_with(word))
}

impl GameLibrary {
    /// A library of `games`, without the tools that Steam installs beside them (see
    /// `is_steam_tool`): they are Steam apps with a manifest, but no one plays them.
    #[must_use]
    pub fn new(mut games: Vec<Game>) -> GameLibrary {
        games
            .retain(|game| !(game.store == Store::Steam && is_steam_tool(Path::new(&game.folder))));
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

    /// The position of the game whose install folder is `folder` or holds it. [`find_index`]
    /// takes the path of a file, and so never matches the install folder itself.
    ///
    /// [`find_index`]: GameLibrary::find_index
    #[must_use]
    pub fn find_folder_index(&self, folder: &Path) -> Option<usize> {
        self.by_folder
            .get(&normalise(&folder.to_string_lossy()))
            .copied()
            .or_else(|| self.find_index(folder))
    }

    /// Reads Steam and Epic from the folders `roots` names. A store that cannot be read is
    /// listed in [`LoadedGames::problems`] and does not stop the other; one that can be read only
    /// in part is listed in [`LoadedGames::incomplete`].
    #[must_use]
    pub fn load(roots: &GameRoots) -> LoadedGames {
        let mut games = Vec::new();
        let mut problems = Vec::new();
        let mut incomplete = Vec::new();
        match &roots.steam {
            Some(steam) => match load_steam(steam, &mut games) {
                Ok(0) => {}
                Ok(_) => incomplete.push(Store::Steam),
                Err(reason) => {
                    problems.push(("steam", reason));
                    incomplete.push(Store::Steam);
                }
            },
            None => problems.push(("steam", "Steam is not installed".to_owned())),
        }
        let mut epic: Vec<Result<usize, String>> = roots
            .epic_manifests
            .iter()
            .map(|folder| load_epic(folder, &mut games))
            .collect();
        epic.extend(
            roots
                .legendary
                .iter()
                .map(|list| load_legendary(list, &mut games)),
        );
        if epic.is_empty() {
            problems.push((
                "epic",
                "neither the Epic Games Launcher nor Heroic or Legendary has installed a game"
                    .to_owned(),
            ));
        }
        if epic.iter().any(|read| !matches!(read, Ok(0))) {
            incomplete.push(Store::Epic);
        }
        // The first of them says why; the games of the others are there all the same.
        problems.extend(
            epic.into_iter()
                .find_map(Result::err)
                .map(|reason| ("epic", reason)),
        );
        LoadedGames {
            library: GameLibrary::new(games),
            problems,
            incomplete,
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

/// Reads the manifests of every library of `steam` into `games` and says how many sources (the
/// list of libraries, a library folder, a manifest) could not be read. An error when none of them
/// gave a game.
fn load_steam(steam: &Path, games: &mut Vec<Game>) -> Result<usize, String> {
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
    Ok(unreadable)
}

/// Reads the manifests of the Epic Games Launcher into `games` and says how many could not be
/// read. An error when the folder itself cannot be listed.
fn load_epic(folder: &Path, games: &mut Vec<Game>) -> Result<usize, String> {
    let entries = fs::read_dir(folder).map_err(|error| error.to_string())?;
    let mut unreadable = 0_usize;
    for entry in entries.flatten().take(MAX_MANIFESTS) {
        if entry
            .path()
            .extension()
            .is_none_or(|extension| extension != "item")
        {
            continue;
        }
        match read_small(&entry.path()).map(|text| epic_manifest(&text)) {
            Ok(Some(app)) => games.push(Game::new(
                Store::Epic,
                &app.app_name,
                &app.display_name,
                &app.install_location,
            )),
            Ok(None) | Err(_) => unreadable += 1,
        }
    }
    Ok(unreadable)
}

/// Reads a list of installed games of Legendary into `games` and says how many of its entries could
/// not be read. An error when the file is no such list.
fn load_legendary(list: &Path, games: &mut Vec<Game>) -> Result<usize, String> {
    let (found, unreadable) = legendary_games(&read_small(list)?)
        .ok_or("the list of installed games of Legendary is damaged")?;
    games.extend(found);
    Ok(unreadable)
}

/// A game in the list of Legendary, reduced to what identifies it.
#[derive(Deserialize)]
struct LegendaryGame {
    title: Option<String>,
    install_path: Option<String>,
    /// An addition to a game, which has an entry of its own with the folder of the game.
    #[serde(default)]
    is_dlc: bool,
}

/// Reads the `installed.json` of Legendary, an object with an entry for each app name of Epic. Gives
/// the games and the number of entries without a folder; `None` when the text is no such object.
pub(in crate::collect) fn legendary_games(text: &str) -> Option<(Vec<Game>, usize)> {
    let entries: BTreeMap<String, serde_json::Value> = serde_json::from_str(text).ok()?;
    let mut games = Vec::new();
    let mut unreadable = 0;
    for (id, entry) in entries {
        match serde_json::from_value::<LegendaryGame>(entry) {
            Ok(game) if game.is_dlc => {}
            Ok(LegendaryGame {
                title,
                install_path: Some(folder),
                ..
            }) if !folder.is_empty() => {
                let name = title.filter(|title| !title.is_empty());
                games.push(Game::new(
                    Store::Epic,
                    &id,
                    name.as_deref().unwrap_or(&id),
                    &folder,
                ));
            }
            Ok(_) | Err(_) => unreadable += 1,
        }
    }
    Some((games, unreadable))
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
            ..GameRoots::default()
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

    // Mistake caught: the games of Epic on Linux unknown, one of them with another key than on
    // Windows, which splits its history, or an addition that shares the folder of its game named in
    // place of it.
    #[test]
    #[cfg_attr(miri, ignore)]
    fn the_games_of_legendary_are_those_of_epic_and_an_addition_is_none() {
        let temp = tempfile::tempdir().expect("a folder");
        let list = temp.path().join("installed.json");
        let text = r#"{
            "Addition": {"title": "Extra Levels", "install_path": "/games/Example", "is_dlc": true},
            "Heron": {"title": "Example Game", "install_path": "/games/Example", "is_dlc": false},
            "Broken": {"title": "No Folder"}
        }"#;
        fs::write(&list, text).expect("write");
        let loaded = GameLibrary::load(&GameRoots {
            legendary: vec![list],
            ..GameRoots::default()
        });
        let game = loaded
            .library
            .find(Path::new("/games/Example/bin/game.exe"))
            .expect("the game");
        assert_eq!(
            (game.key().as_str(), game.name.as_str()),
            ("epic:Heron", "Example Game")
        );
        assert_eq!(loaded.incomplete, [Store::Epic]);
        assert!(legendary_games("[1]").is_none());
    }

    // Mistake caught: the compatibility tool and the runtimes that Steam installs beside the
    // games taken for games, which makes every game that runs under them one game named after the
    // tool, or a game whose name begins with `Proton` taken for a tool.
    #[test]
    fn the_tools_steam_installs_are_not_games() {
        let common = "/home/x/.steam/steamapps/common";
        let library = GameLibrary::new(vec![
            Game::new(
                Store::Steam,
                "2805730",
                "Proton 9.0",
                &format!("{common}/Proton 9.0"),
            ),
            Game::new(
                Store::Steam,
                "1493710",
                "Proton Experimental",
                &format!("{common}/Proton - Experimental"),
            ),
            Game::new(
                Store::Steam,
                "1628350",
                "Steam Linux Runtime 3.0 (sniper)",
                &format!("{common}/SteamLinuxRuntime_sniper"),
            ),
            Game::new(
                Store::Steam,
                "1",
                "Proton Pulse",
                &format!("{common}/Proton Pulse"),
            ),
            Game::new(
                Store::Steam,
                "2",
                "Example Game",
                &format!("{common}/Example Game"),
            ),
        ]);
        let names: Vec<&str> = library.games().iter().map(|g| g.name.as_str()).collect();
        assert_eq!(names, vec!["Proton Pulse", "Example Game"]);
        assert!(is_steam_tool(Path::new(
            "/home/x/.steam/steamapps/common/Proton 9.0/files/bin/wine64-preloader"
        )));
        assert!(!is_steam_tool(Path::new(
            "/home/x/.steam/steamapps/common/Example Game/game.exe"
        )));
    }

    // Mistake caught: a drive that is not connected at the hourly reading dropping its games from
    // the library, which turns a game that is running into an ordinary program; or a game that
    // was uninstalled staying for ever because the merge never lets go.
    #[test]
    #[cfg_attr(miri, ignore)]
    fn a_library_that_cannot_be_read_keeps_the_games_known_from_it() {
        let temp = tempfile::tempdir().expect("a folder");
        let steam = temp.path().join("steam");
        let away = temp.path().join("away");
        fs::create_dir_all(steam.join("steamapps")).expect("create");
        let listing = format!(
            "\"libraryfolders\" {{ \"0\" {{ \"path\" \"{}\" }} \"1\" {{ \"path\" \"{}\" }} }}",
            steam.to_string_lossy().replace('\\', "\\\\"),
            away.to_string_lossy().replace('\\', "\\\\")
        );
        fs::write(steam.join("steamapps/libraryfolders.vdf"), listing).expect("write");
        fs::write(steam.join("steamapps/appmanifest_1000.acf"), MANIFEST).expect("write");
        let previous = GameLibrary::new(vec![Game::new(
            Store::Steam,
            "2000",
            "Second Game",
            &away.join("steamapps/common/Second Game").to_string_lossy(),
        )]);
        let roots = GameRoots {
            steam: Some(steam),
            ..GameRoots::default()
        };

        let loaded = GameLibrary::load(&roots);
        assert_eq!(loaded.incomplete, vec![Store::Steam]);
        let keys = |library: &GameLibrary| -> Vec<String> {
            library.games().iter().map(Game::key).collect()
        };
        assert_eq!(
            keys(&loaded.keeping(&previous)),
            ["steam:1000", "steam:2000"]
        );

        // The drive is back and no longer holds the game: it was uninstalled, and is dropped.
        fs::create_dir_all(away.join("steamapps")).expect("create");
        let loaded = GameLibrary::load(&roots);
        assert!(loaded.incomplete.is_empty(), "{:?}", loaded.incomplete);
        assert_eq!(keys(&loaded.keeping(&previous)), ["steam:1000"]);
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
