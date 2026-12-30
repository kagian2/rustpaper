//! Turning what the user picked (a file, folder or address)
//! into something a wallpaper engine can play, including Lively and Wallpaper
//! Engine projects.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde_json::{Map, Value};

#[derive(Debug, Clone, PartialEq)]
pub enum Media {
    Shader(String),
    Image(PathBuf),
    Gif(PathBuf),
    Video(PathBuf),
    /// A page inside a folder, served from a private local address.
    Page { root: PathBuf, file: String, props: Props },
    Url(String),
    /// A picture that `render/scene.rs` moves.
    Scene { picture: PathBuf, props: Value },
}

#[derive(Debug, Clone, PartialEq)]
pub enum Props {
    None,
    Lively(Value),
    WallpaperEngine(Value),
}

#[derive(Debug, Clone)]
pub struct Item {
    pub title: String,
    pub media: Media,
    pub preview: Option<PathBuf>,
}

impl Media {
    pub fn kind(&self) -> &'static str {
        match self {
            Media::Shader(_) => "Shader",
            Media::Image(_) => "Image",
            Media::Gif(_) => "GIF",
            Media::Video(_) => "Video",
            Media::Page { .. } | Media::Url(_) => "Web",
            Media::Scene { .. } => "Living picture",
        }
    }

    /// What it lets people change.
    pub fn props(&self) -> Option<&Value> {
        match self {
            Media::Page { props: Props::Lively(p) | Props::WallpaperEngine(p), .. } | Media::Scene { props: p, .. } => Some(p),
            _ => None,
        }
    }
}

impl Item {
    /// Put the user's values in place of the defaults.
    pub fn with(mut self, values: Option<&Map<String, Value>>) -> Self {
        if let Media::Page { props: Props::Lively(p) | Props::WallpaperEngine(p), .. } | Media::Scene { props: p, .. } = &mut self.media {
            for (name, value) in values.into_iter().flatten() {
                if let Some(old) = p.get_mut(name).and_then(|d| d.get_mut("value")) {
                    *old = value.clone();
                }
            }
        }
        self
    }

    /// What the page lets people change, for the settings window.
    pub fn choices(&self) -> Value {
        if let Media::Scene { props, .. } = &self.media {
            return props.clone();
        }
        let Media::Page { root, props: Props::Lively(p) | Props::WallpaperEngine(p), .. } = &self.media else {
            return Value::Null;
        };
        let mut p = p.clone();
        for d in p.as_object_mut().into_iter().flat_map(|o| o.values_mut()) {
            // Files to choose from, by name.
            if d["type"] == "folderDropdown"
                && let Some(folder) = d["folder"].as_str().filter(|f| !f.contains("..") && !f.contains(':'))
            {
                let filter = d["filter"].as_str().unwrap_or("*").to_lowercase();
                let ends: Vec<&str> = filter.split('|').map(|f| f.trim_start_matches('*')).collect();
                let files = std::fs::read_dir(root.join(folder)).into_iter().flatten().flatten();
                let mut names: Vec<String> = files.filter_map(|f| f.file_name().into_string().ok()).collect();
                names.retain(|n| ends.iter().any(|e| n.to_lowercase().ends_with(e)));
                names.sort();
                d["files"] = names.into();
            }
        }
        p
    }
}

/// One changed value, the way a Lively page wants it.
pub fn lively_value(definition: &Value, value: &Value) -> Value {
    match (definition["type"].as_str(), definition["folder"].as_str(), value.as_str()) {
        (Some("folderDropdown"), Some(f), Some(v)) => format!("{f}/{v}").into(),
        _ => value.clone(),
    }
}

pub fn resolve(source: &str) -> Result<Item> {
    if source.starts_with("https://") || source.starts_with("http://") {
        let title = source.split('/').nth(2).unwrap_or(source).to_string();
        return Ok(Item { title, media: Media::Url(source.into()), preview: None });
    }
    let path = Path::new(source);
    if path.is_dir() {
        return resolve_folder(path);
    }
    if !path.is_file() {
        bail!("file not found: {source}");
    }
    match path.file_name().and_then(|n| n.to_str()) {
        Some("LivelyInfo.json" | "project.json") => resolve_folder(path.parent().context("no folder")?),
        _ => {
            let title = crate::library::entry(path)
                .map(|e| e.title.clone())
                .or_else(|| crate::shop::title(path))
                .unwrap_or_else(|| stem(path));
            Ok(Item { title, media: by_extension(path)?, preview: None })
        }
    }
}

fn stem(p: &Path) -> String {
    p.file_stem().unwrap_or_default().to_string_lossy().into_owned()
}

fn by_extension(path: &Path) -> Result<Media> {
    let ext = path.extension().unwrap_or_default().to_string_lossy().to_lowercase();
    Ok(match ext.as_str() {
        "png" | "jpg" | "jpeg" | "bmp" | "webp" => Media::Image(path.into()),
        "gif" => Media::Gif(path.into()),
        "mp4" | "m4v" | "mov" | "mkv" | "webm" | "wmv" | "avi" => Media::Video(path.into()),
        "html" | "htm" => page(path, Props::None)?,
        "glsl" | "frag" => Media::Shader(
            std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?,
        ),
        other => bail!("unsupported file type: .{other}"),
    })
}

fn page(path: &Path, props: Props) -> Result<Media> {
    Ok(Media::Page {
        root: path.parent().context("page has no folder")?.into(),
        file: path.file_name().context("page has no name")?.to_string_lossy().into_owned(),
        props,
    })
}

fn read_json(path: &Path) -> Result<Value> {
    let text = std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    serde_json::from_str(text.trim_start_matches('\u{feff}'))
        .with_context(|| format!("parsing {}", path.display()))
}

/// Join a file name taken from a downloaded project, refusing to leave it.
fn inside(dir: &Path, name: &str) -> Result<PathBuf> {
    use std::path::Component::*;
    let rel = Path::new(name);
    if name.is_empty() || !rel.components().all(|c| matches!(c, Normal(_) | CurDir)) {
        bail!("project points outside its folder: {name:?}");
    }
    let path = dir.join(rel);
    if !path.is_file() {
        bail!("project file is missing: {name}");
    }
    Ok(path)
}

const SCENE: &str = "scene.json";

/// Where living pictures are kept, each in a folder of its own.
pub fn scenes() -> PathBuf {
    crate::config::local_dir().join("scenes")
}

/// Turn a picture into one that moves. Returns its folder.
pub fn make_scene(picture: &Path) -> Result<String> {
    make_scene_in(picture, &scenes())
}

fn make_scene_in(picture: &Path, all: &Path) -> Result<String> {
    if !matches!(by_extension(picture)?, Media::Image(_)) {
        bail!("it must be a picture");
    }
    let name: String = stem(picture).chars().map(|c| if c.is_alphanumeric() || " -_".contains(c) { c } else { ' ' }).take(50).collect();
    // Never only a name that Windows keeps for itself, like con.
    let name = format!("{} living", name.trim()).trim().to_string();
    std::fs::create_dir_all(all)?;
    let dir = (1..1000).map(|n| all.join(if n == 1 { name.clone() } else { format!("{name} {n}") })).find(|d| std::fs::create_dir(d).is_ok()).context("its folder cannot be made")?;
    let file = format!("picture.{}", picture.extension().unwrap_or_default().to_string_lossy().to_lowercase());
    let done = std::fs::copy(picture, dir.join(&file))
        .map_err(anyhow::Error::from)
        .and_then(|_| Ok(std::fs::write(dir.join(SCENE), serde_json::to_vec_pretty(&serde_json::json!({ "title": stem(picture), "picture": file, "values": {} }))?)?))
        .and_then(|()| image::ImageReader::open(dir.join(&file))?.with_guessed_format()?.into_dimensions().context("this picture cannot be read"));
    if let Err(e) = done {
        let _ = std::fs::remove_dir_all(&dir);
        return Err(e);
    }
    Ok(dir.to_string_lossy().into_owned())
}

fn scene(dir: &Path) -> Result<Item> {
    let info = read_json(&dir.join(SCENE))?;
    let picture = inside(dir, info["picture"].as_str().unwrap_or_default())?;
    if !matches!(by_extension(&picture)?, Media::Image(_)) || !picture.is_file() {
        bail!("its picture is gone");
    }
    let title = info["title"].as_str().filter(|t| !t.is_empty()).unwrap_or("Untitled").to_string();
    let props = crate::render::scene::knobs(info["values"].as_object().unwrap_or(&Map::new()));
    Ok(Item { title, media: Media::Scene { picture, props }, preview: None })
}

fn resolve_folder(dir: &Path) -> Result<Item> {
    if dir.join(SCENE).is_file() {
        return scene(dir);
    }
    if dir.join("LivelyInfo.json").is_file() {
        return lively(dir);
    }
    if dir.join("project.json").is_file() {
        return wallpaper_engine(dir);
    }
    if dir.join("index.html").is_file() {
        let title = dir.file_name().unwrap_or_default().to_string_lossy().into_owned();
        return Ok(Item { title, media: page(&dir.join("index.html"), Props::None)?, preview: None });
    }
    bail!("no wallpaper found in {}", dir.display())
}

fn lively(dir: &Path) -> Result<Item> {
    let info = read_json(&dir.join("LivelyInfo.json"))?;
    let text = |k: &str| info[k].as_str().unwrap_or_default();
    let file = text("FileName");
    let media = match info["Type"].as_i64() {
        Some(3) if file.starts_with("http") => Media::Url(file.into()),
        // Web pages, video, GIF and pictures. The rest are external programs.
        Some(1 | 2 | 7 | 8 | 11) => {
            let path = if info["IsAbsolutePath"] == true { PathBuf::from(file) } else { inside(dir, file)? };
            match by_extension(&path)? {
                Media::Page { .. } => {
                    let props = read_json(&dir.join("LivelyProperties.json"));
                    page(&path, props.map_or(Props::None, Props::Lively))?
                }
                m => m,
            }
        }
        t => bail!("Lively wallpaper type {t:?} (a program or stream) is not supported"),
    };
    Ok(Item {
        title: Some(text("Title")).filter(|t| !t.is_empty()).unwrap_or("Untitled").into(),
        media,
        preview: inside(dir, text("Thumbnail")).ok(),
    })
}

fn wallpaper_engine(dir: &Path) -> Result<Item> {
    let info = read_json(&dir.join("project.json"))?;
    let text = |k: &str| info[k].as_str().unwrap_or_default();
    let path = match text("type").to_lowercase().as_str() {
        "video" | "web" => inside(dir, text("file"))?,
        other => bail!("Wallpaper Engine {other:?} projects are not supported"),
    };
    let media = match by_extension(&path)? {
        Media::Page { .. } => {
            let props = info["general"]["properties"].clone();
            page(&path, if props.is_object() { Props::WallpaperEngine(props) } else { Props::None })?
        }
        m => m,
    };
    Ok(Item {
        title: Some(text("title")).filter(|t| !t.is_empty()).unwrap_or("Untitled").into(),
        media,
        preview: inside(dir, text("preview")).ok(),
    })
}

/// The `name -> value` pairs a Lively page expects at start.
pub fn lively_values(props: &Value) -> Map<String, Value> {
    let mut out = Map::new();
    for (name, p) in props.as_object().into_iter().flatten() {
        let value = match p["type"].as_str() {
            None | Some("label" | "button") => continue,
            Some("folderDropdown") => match (p["folder"].as_str(), p["value"].as_str()) {
                (Some(f), Some(v)) => format!("{f}/{v}").into(),
                _ => continue,
            },
            _ => p["value"].clone(),
        };
        out.insert(name.clone(), value);
    }
    out
}

/// Where Lively keeps wallpapers: installed by itself, and from the Store.
pub fn lively_folders() -> Vec<PathBuf> {
    let Some(local) = std::env::var_os("LOCALAPPDATA").map(PathBuf::from) else { return Vec::new() };
    let mut all = vec![local.join(r"Lively Wallpaper\Library\wallpapers")];
    for p in std::fs::read_dir(local.join("Packages")).into_iter().flatten().flatten() {
        if p.file_name().to_string_lossy().contains("LivelyWallpaper") {
            all.push(p.path().join(r"LocalCache\Local\Lively Wallpaper\Library\wallpapers"));
        }
    }
    all
}

pub fn engine_folders() -> Vec<PathBuf> {
    let Some(steam) = crate::platform::steam_path() else { return Vec::new() };
    vec![
        steam.join(r"steamapps\workshop\content\431960"),
        steam.join(r"steamapps\common\wallpaper_engine\projects\myprojects"),
    ]
}

/// Wallpapers from installed Lively and Wallpaper Engine libraries.
/// Returns what can be played and how many cannot.
pub fn scan_installed() -> (Vec<String>, usize) {
    let mut roots = lively_folders();
    roots.extend(engine_folders());
    let (mut found, mut skipped) = (Vec::new(), 0);
    for dir in roots.iter().filter_map(|r| std::fs::read_dir(r).ok()).flatten().flatten() {
        let path = dir.path();
        if path.is_dir() {
            match resolve_folder(&path) {
                Ok(_) => found.push(path.to_string_lossy().into_owned()),
                Err(e) => {
                    log::info!("not imported: {}: {e:#}", path.display());
                    skipped += 1;
                }
            }
        }
    }
    found.sort();
    (found, skipped)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project(name: &str, files: &[(&str, &str)]) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("rustpaper-test-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for (f, text) in files {
            std::fs::write(dir.join(f), text).unwrap();
        }
        dir
    }

    #[test]
    fn reads_wallpaper_engine_projects() {
        let d = project("we", &[
            ("project.json", r#"{"type":"Video","file":"a.mp4","title":"Sea","preview":"p.jpg"}"#),
            ("a.mp4", ""),
            ("p.jpg", ""),
        ]);
        let item = resolve(d.to_str().unwrap()).unwrap();
        assert_eq!((item.title.as_str(), item.media), ("Sea", Media::Video(d.join("a.mp4"))));
        assert!(item.preview.is_some());
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn reads_lively_projects_with_properties() {
        let d = project("lively", &[
            ("LivelyInfo.json", "\u{feff}{\"Type\":1,\"FileName\":\"i.html\",\"Title\":\"Rain\"}"),
            ("LivelyProperties.json", r#"{"speed":{"type":"slider","value":3},"x":{"type":"label","value":"hi"}}"#),
            ("i.html", ""),
        ]);
        let Media::Page { props: Props::Lively(p), .. } = resolve(d.to_str().unwrap()).unwrap().media else {
            panic!("expected a page with properties")
        };
        assert_eq!(serde_json::to_string(&lively_values(&p)).unwrap(), r#"{"speed":3}"#);
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn a_picture_comes_alive() {
        let d = std::env::temp_dir().join(format!("rp-scene-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        image::RgbImage::new(32, 18).save(d.join("My photo.png")).unwrap();
        std::fs::write(d.join("no.png"), b"nothing").unwrap();
        let made = make_scene_in(&d.join("My photo.png"), &d.join("all")).unwrap();
        assert!(make_scene_in(&d.join("My photo.png"), &d.join("all")).unwrap().ends_with("My photo living 2"));
        assert!(make_scene_in(&d.join("no.png"), &d.join("all")).is_err() && make_scene_in(&d.join("a.mp4"), &d.join("all")).is_err());
        assert_eq!(std::fs::read_dir(d.join("all")).unwrap().count(), 2, "a failed one leaves nothing");
        let item = resolve(&made).unwrap().with(serde_json::json!({ "rain": 80 }).as_object());
        assert_eq!((item.title.as_str(), item.media.kind()), ("My photo", "Living picture"));
        assert_eq!((item.choices()["rain"]["value"].as_f64(), item.choices()["depth"]["value"].as_f64()), (Some(80.0), Some(60.0)));
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn projects_cannot_escape_their_folder() {
        for file in [r"..\\..\\secret.html", "C:/Windows/win.ini", ""] {
            let json = format!(r#"{{"type":"web","file":"{file}"}}"#);
            let d = project("escape", &[("project.json", &json)]);
            assert!(resolve(d.to_str().unwrap()).is_err(), "{file}");
            std::fs::remove_dir_all(d).unwrap();
        }
    }

    #[test]
    fn unsupported_things_say_so() {
        let d = project("scene", &[("project.json", r#"{"type":"scene","file":"scene.json"}"#)]);
        assert!(resolve(d.to_str().unwrap()).unwrap_err().to_string().contains("scene"));
        std::fs::remove_dir_all(d).unwrap();
        assert!(resolve(r"C:\nope\nope.mp4").is_err());
    }
}
