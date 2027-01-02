//! Looks for the programs of Windows itself, worn from inside: what the
//! library in `taskbar/` is told to do there. Each is made of a theme and a
//! few choices, and colors the parts the program is really built of.

use std::{
    collections::HashMap,
    os::windows::process::CommandExt,
    sync::{
        Mutex,
        mpsc::{Receiver, Sender, channel},
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use windows::Win32::{
    Foundation::*,
    System::{DataExchange::COPYDATASTRUCT, LibraryLoader::*, Threading::*},
    UI::WindowsAndMessaging::*,
};
use windows_core::{GUID, HRESULT, HSTRING, PCWSTR, s, w};

use crate::{
    admin,
    colors::{self, Rgb},
    config::{Looks, Wear},
    rules, shell,
    theme::{self, Palette, bright},
};

#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum App {
    Explorer,
    Tasks,
    Settings,
    Notepad,
    Calculator,
}

impl App {
    pub fn of(exe: &str) -> Option<Self> {
        let all = [("explorer.exe", Self::Explorer), ("taskmgr.exe", Self::Tasks), ("systemsettings.exe", Self::Settings), ("notepad.exe", Self::Notepad), ("calculatorapp.exe", Self::Calculator)];
        all.into_iter().find(|a| a.0.eq_ignore_ascii_case(exe)).map(|a| a.1)
    }

    /// Made with the XAML that comes with apps, not the one in Windows.
    pub fn newer(self) -> bool {
        matches!(self, Self::Explorer | Self::Notepad)
    }
}

fn mix(a: Rgb, b: Rgb, k: f32) -> Rgb {
    std::array::from_fn(|i| (a[i] as f32 + (b[i] as f32 - a[i] as f32) * k).round().clamp(0.0, 255.0) as u8)
}

fn hex(c: Rgb) -> String {
    clear(c, 1.0)
}

fn clear([r, g, b]: Rgb, a: f32) -> String {
    format!("#{:02x}{r:02x}{g:02x}{b:02x}", (a.clamp(0.0, 1.0) * 255.0).round() as u8)
}

/// The colors by what they are for.
struct Tones {
    /// The window, and what lies on it.
    back: Rgb,
    card: Rgb,
    button: Rgb,
    over: Rgb,
    down: Rgb,
    field: Rgb,
    text: Rgb,
    quiet: Rgb,
    faint: Rgb,
    accent: Rgb,
    on: Rgb,
}

impl Tones {
    fn new(p: &Palette) -> Self {
        let light = bright(p.base) > bright(p.text);
        // A black theme stays black; others get a deeper frame around them.
        let back = if light { mix(p.base, p.raised, 0.55) } else { mix(p.base, [0; 3], 0.22) };
        let card = if bright(p.base) < 0.02 { mix(p.base, p.raised, 0.5) } else { p.base };
        let button = mix(card, p.raised, 0.75);
        Self {
            back,
            card,
            button,
            over: mix(button, p.text, 0.08),
            down: mix(button, back, 0.45),
            field: mix(card, p.raised, 0.45),
            text: p.text,
            quiet: mix(p.text, card, 0.28),
            faint: mix(p.text, card, 0.5),
            accent: p.accent,
            on: if bright(p.accent) > 0.5 { mix(p.accent, [0; 3], 0.86) } else { [255; 3] },
        }
    }
}

/// Every color the design of Windows is made of, by its name there.
fn book(app: App, t: &Tones, w: &Wear) -> String {
    let mut all = String::new();
    let mut set = |names: &str, c: String| {
        for n in names.split_whitespace() {
            all += &format!("<SolidColorBrush x:Key=\"{n}\" Color=\"{c}\"/>");
        }
    };
    let none = "#00000000".to_string();
    // How much of what is behind can be seen.
    let solid = 1.0 - w.clear.min(100) as f32 * 0.0055;
    let line = clear(t.text, 0.085);
    let (hover, press) = (clear(t.text, 0.075), clear(t.text, 0.045));
    let (button, over, down) = (clear(t.button, solid.max(0.7)), hex(t.over), hex(t.down));

    set("TextFillColorPrimaryBrush TextControlForeground TextControlForegroundPointerOver TextControlForegroundFocused ButtonForeground ButtonForegroundPointerOver AppBarButtonForeground AppBarButtonForegroundPointerOver AppBarToggleButtonForeground NavigationViewItemForeground NavigationViewItemForegroundPointerOver NavigationViewItemForegroundSelected NavigationViewItemForegroundSelectedPointerOver ListViewItemForeground ListViewItemForegroundSelected ListViewItemForegroundPointerOver MenuFlyoutItemForeground MenuFlyoutItemForegroundPointerOver MenuBarItemForeground MenuFlyoutSubItemForeground TabViewItemHeaderForegroundSelected TabViewItemIconForegroundSelected ComboBoxForeground ToggleSwitchContentForeground CheckBoxForegroundUnchecked CheckBoxForegroundChecked HyperlinkButtonForegroundPointerOver CommandBarForeground ExpanderHeaderForeground SettingsCardForeground BreadcrumbBarForegroundBrush BreadcrumbBarCurrentNormalForegroundBrush", hex(t.text));
    set("TextFillColorSecondaryBrush TextControlPlaceholderForeground TextControlPlaceholderForegroundPointerOver TextControlPlaceholderForegroundFocused ButtonForegroundPressed AppBarButtonForegroundPressed NavigationViewItemForegroundPressed NavigationViewItemHeaderForeground TabViewItemHeaderForeground TabViewItemHeaderForegroundPointerOver TabViewItemIconForeground TabViewButtonForeground MenuFlyoutItemKeyboardAcceleratorTextForeground TextControlButtonForeground TextControlHeaderForeground BreadcrumbBarNormalForegroundBrush", hex(t.quiet));
    set("TextFillColorTertiaryBrush MenuFlyoutSubItemChevron", hex(t.faint));
    set("TextFillColorDisabledBrush ButtonForegroundDisabled AppBarButtonForegroundDisabled ControlStrongFillColorDisabledBrush", clear(t.text, 0.36));
    set("AccentTextFillColorPrimaryBrush AccentTextFillColorSecondaryBrush AccentTextFillColorTertiaryBrush HyperlinkButtonForeground HyperlinkButtonForegroundPressed NavigationViewSelectionIndicatorForeground ListViewItemSelectionIndicatorBrush ListViewItemSelectionIndicatorPointerOverBrush TextControlBorderBrushFocused TextControlSelectionHighlightColor ProgressBarForeground ProgressRingForegroundThemeBrush PivotHeaderItemSelectedPipeFill", hex(t.accent));
    set("TextOnAccentFillColorPrimaryBrush TextOnAccentFillColorSecondaryBrush TextOnAccentFillColorSelectedTextBrush AccentButtonForeground AccentButtonForegroundPointerOver AccentButtonForegroundPressed ToggleSwitchKnobFillOn ToggleSwitchKnobFillOnPointerOver ToggleSwitchKnobFillOnPressed CheckBoxCheckGlyphForegroundChecked ToggleButtonForegroundChecked ToggleButtonForegroundCheckedPointerOver", hex(t.on));

    set("AccentFillColorDefaultBrush AccentButtonBackground ToggleSwitchFillOn ToggleSwitchStrokeOn CheckBoxCheckBackgroundFillChecked ToggleButtonBackgroundChecked SliderTrackValueFill SliderThumbBackground RadioButtonOuterEllipseCheckedFill AccentFillColorSelectedTextBackgroundBrush", hex(t.accent));
    set("AccentFillColorSecondaryBrush AccentButtonBackgroundPointerOver ToggleSwitchFillOnPointerOver CheckBoxCheckBackgroundFillCheckedPointerOver ToggleButtonBackgroundCheckedPointerOver SliderTrackValueFillPointerOver SliderThumbBackgroundPointerOver", hex(mix(t.accent, t.text, 0.14)));
    set("AccentFillColorTertiaryBrush AccentButtonBackgroundPressed ToggleSwitchFillOnPressed CheckBoxCheckBackgroundFillCheckedPressed ToggleButtonBackgroundCheckedPressed SliderTrackValueFillPressed SliderThumbBackgroundPressed", hex(mix(t.accent, t.back, 0.18)));

    set("ControlFillColorDefaultBrush ButtonBackground ToggleButtonBackground RepeatButtonBackground ComboBoxBackground DropDownButtonBackground SplitButtonBackground CalcButtonAltFillColorDefaultBrush", button.clone());
    set("ControlFillColorSecondaryBrush ButtonBackgroundPointerOver ToggleButtonBackgroundPointerOver RepeatButtonBackgroundPointerOver ComboBoxBackgroundPointerOver SplitButtonBackgroundPointerOver CalcButtonAltFillColorHoverBrush CalcButtonFillColorHoverBrush", over);
    set("ControlFillColorTertiaryBrush ButtonBackgroundPressed ToggleButtonBackgroundPressed RepeatButtonBackgroundPressed ComboBoxBackgroundPressed SplitButtonBackgroundPressed CalcButtonAltFillColorPressedBrush CalcButtonFillColorPressedBrush", down);
    set("CalcButtonFillColorDefaultBrush", clear(mix(t.button, t.text, 0.045), solid.max(0.7)));
    set("ControlFillColorDisabledBrush ButtonBackgroundDisabled ComboBoxBackgroundDisabled CalcButtonAltFillColorDisabledBrush CalcButtonFillColorDisabledBrush", clear(t.button, 0.5));
    set("TextControlBackground AutoSuggestBoxBackground ControlAltFillColorSecondaryBrush", clear(t.field, solid.max(0.7)));
    set("TextControlBackgroundPointerOver ControlAltFillColorTertiaryBrush", hex(mix(t.field, t.text, 0.05)));
    set("TextControlBackgroundFocused ControlFillColorInputActiveBrush", hex(mix(t.field, t.back, 0.5)));
    set("TextControlBorderBrush TextControlBorderBrushPointerOver ControlStrokeColorDefaultBrush ControlStrokeColorSecondaryBrush ButtonBorderBrush ButtonBorderBrushPointerOver ButtonBorderBrushPressed ComboBoxBorderBrush ComboBoxBorderBrushPointerOver ToggleButtonBorderBrush ToggleButtonBorderBrushPointerOver ControlElevationBorderBrush TextControlElevationBorderBrush CardStrokeColorDefaultBrush CardStrokeColorDefaultSolidBrush SurfaceStrokeColorDefaultBrush SurfaceStrokeColorFlyoutBrush DividerStrokeColorDefaultBrush NavigationViewItemSeparatorForeground MenuFlyoutPresenterBorderBrush FlyoutBorderThemeBrush TabViewBorderBrush NavigationViewContentGridBorderBrush ExpanderHeaderBorderBrush ExpanderContentBorderBrush SettingsCardBorderBrush ToolTipBorderBrush AppBarSeparatorForeground", line);
    set("ControlStrongStrokeColorDefaultBrush ToggleSwitchStrokeOff CheckBoxCheckBackgroundStrokeUnchecked ControlStrongFillColorDefaultBrush ScrollBarThumbFill ScrollBarPanningThumbBackground ToggleSwitchKnobFillOff", clear(t.text, 0.5));

    set("SubtleFillColorSecondaryBrush AppBarButtonBackgroundPointerOver AppBarToggleButtonBackgroundPointerOver NavigationViewItemBackgroundPointerOver ListViewItemBackgroundPointerOver MenuFlyoutItemBackgroundPointerOver MenuFlyoutSubItemBackgroundPointerOver MenuBarItemBackgroundPointerOver HyperlinkButtonBackgroundPointerOver TabViewItemHeaderBackgroundPointerOver TabViewButtonBackgroundPointerOver TabViewItemHeaderCloseButtonBackgroundPointerOver TextControlButtonBackgroundPointerOver NavigationViewButtonBackgroundPointerOver", hover.clone());
    set("SubtleFillColorTertiaryBrush AppBarButtonBackgroundPressed AppBarToggleButtonBackgroundPressed NavigationViewItemBackgroundPressed ListViewItemBackgroundPressed MenuFlyoutItemBackgroundPressed MenuFlyoutSubItemBackgroundPressed MenuBarItemBackgroundPressed HyperlinkButtonBackgroundPressed TabViewItemHeaderBackgroundPressed TabViewButtonBackgroundPressed TextControlButtonBackgroundPressed NavigationViewButtonBackgroundPressed", press);
    let chosen = clear(mix(t.accent, t.text, 0.3), 0.15);
    set("NavigationViewItemBackgroundSelected ListViewItemBackgroundSelected AppBarToggleButtonBackgroundChecked MenuBarItemBackgroundSelected", chosen);
    set("NavigationViewItemBackgroundSelectedPointerOver NavigationViewItemBackgroundSelectedPressed ListViewItemBackgroundSelectedPointerOver ListViewItemBackgroundSelectedPressed AppBarToggleButtonBackgroundCheckedPointerOver", clear(mix(t.accent, t.text, 0.3), 0.21));
    set("SubtleFillColorTransparentBrush AppBarButtonBackground AppBarButtonBackgroundDisabled NavigationViewItemBackground ListViewItemBackground CommandBarBackground CommandBarBackgroundOpen NavigationViewContentBackground NavigationViewTopPaneBackground TabViewBackground TabViewItemHeaderBackground TabViewButtonBackground TabViewItemHeaderCloseButtonBackground TabViewItemHeaderSelectedCloseButtonBackground TabViewItemHeaderPointerOverCloseButtonBackground", none);

    // Surfaces. Flyouts are always solid, or nobody can read them.
    let card = clear(t.card, solid * solid);
    set("CardBackgroundFillColorDefaultBrush CardBackgroundFillColorSecondaryBrush SettingsCardBackground ExpanderHeaderBackground ExpanderContentBackground LayerFillColorDefaultBrush LayerOnMicaBaseAltFillColorDefaultBrush LayerOnMicaBaseAltFillColorSecondaryBrush LayerOnAccentAcrylicFillColorDefaultBrush", card.clone());
    set("SettingsCardBackgroundPointerOver LayerFillColorAltBrush", clear(mix(t.card, t.text, 0.05), solid));
    set("TabViewItemHeaderBackgroundSelected TabViewSelectedItemBorderBrush", hex(mix(t.button, t.text, 0.03)));
    set("SolidBackgroundFillColorBaseBrush SolidBackgroundFillColorBaseAltBrush SolidBackgroundFillColorSecondaryBrush ApplicationPageBackgroundThemeBrush", hex(t.back));
    set("SolidBackgroundFillColorTertiaryBrush SolidBackgroundFillColorQuarternaryBrush ControlSolidFillColorDefaultBrush", hex(t.button));
    set("AcrylicBackgroundFillColorDefaultBrush AcrylicBackgroundFillColorBaseBrush AcrylicInAppFillColorDefaultBrush AcrylicInAppFillColorBaseBrush FlyoutPresenterBackground MenuFlyoutPresenterBackground ToolTipBackground AutoSuggestBoxSuggestionsListBackground ComboBoxDropDownBackground ContentDialogBackground", hex(mix(t.card, t.button, 0.6)));
    if app == App::Calculator {
        set("NavigationViewDefaultPaneBackground DarkAcrylicInAppFillColorDefaultBrush LightAcrylicInAppFillColorDefaultBrush", hex(mix(t.back, t.card, 0.7)));
    }
    for (n, k) in [("", 0.0), ("Light1", 0.0), ("Light2", 0.0), ("Light3", 0.12), ("Dark1", -0.1), ("Dark2", -0.1), ("Dark3", -0.25)] {
        let c = if k < 0.0 { mix(t.accent, [0; 3], -k) } else { mix(t.accent, [255; 3], k) };
        all += &format!("<Color x:Key=\"SystemAccentColor{n}\">{}</Color>", hex(c));
    }
    let r = w.round.min(20);
    let all = format!("{all}<CornerRadius x:Key=\"ControlCornerRadius\">{}</CornerRadius><CornerRadius x:Key=\"OverlayCornerRadius\">{}</CornerRadius>", r.min(16), r);
    format!(
        "<ResourceDictionary xmlns=\"http://schemas.microsoft.com/winfx/2006/xaml/presentation\" xmlns:x=\"http://schemas.microsoft.com/winfx/2006/xaml\"><ResourceDictionary.ThemeDictionaries><ResourceDictionary x:Key=\"Default\">{all}</ResourceDictionary><ResourceDictionary x:Key=\"Light\">{all}</ResourceDictionary></ResourceDictionary.ThemeDictionaries></ResourceDictionary>"
    )
}

/// The color of the window where the program draws nothing.
pub fn ground(p: &Palette) -> Rgb {
    Tones::new(p).back
}

/// What the library gets for one program. Nothing for `None`.
pub fn spec(app: App, look: Option<(&Palette, &Wear)>, owner: isize) -> String {
    let mut all = format!("{}\nowner {owner}\n", if app.newer() { "newer" } else { "older" });
    let Some((p, w)) = look else { return all };
    let t = Tones::new(p);
    let has = |what: &str| w.extras.iter().any(|e| e == what);
    all += &format!("colors {}\n", book(app, &t, w));
    let mut set = |path: &str, what: &[(&str, String)]| {
        let what: String = what.iter().map(|(k, v)| format!(" | {k}={v}")).collect();
        all += &format!("set {path}{what}\n");
    };
    let s = |v: &str| v.to_string();
    let solid = 1.0 - w.clear.min(100) as f32 * 0.0055;
    let r = w.round.min(20);
    let (small, pill) = (r.min(12), r.min(16));
    let (line, back, card) = (clear(t.text, 0.085), clear(t.back, if w.clear > 0 { solid * 0.8 } else { 1.0 }), clear(t.card, solid * solid));
    let none = || s("#00000000");
    // Behind everything in programs that have no other way to be seen through.
    let ground = if w.clear > 0 && !app.newer() {
        format!("<AcrylicBrush xmlns=\"http://schemas.microsoft.com/winfx/2006/xaml/presentation\" BackgroundSource=\"HostBackdrop\" TintColor=\"{0}\" FallbackColor=\"{0}\" TintOpacity=\"{1:.2}\" TintLuminosityOpacity=\"{1:.2}\"/>", hex(t.back), solid * 0.85)
    } else {
        back.clone()
    };
    match app {
        App::Explorer => {
            // Tabs, address and toolbar are three strips on one ground.
            // The window itself has the color behind the tabs: its buttons are
            // below all of this.
            // On glass all three get the same thin tint, which leaves those
            // buttons bright enough.
            let thin = clear(t.back, 0.5 - w.clear.min(100) as f32 * 0.003);
            let (strips, tabs) = if w.clear > 0 { (thin.clone(), thin) } else { (back.clone(), none()) };
            for strip in ["NavigationBarControl > Grid#NavigationBarControlGrid", "CommandBarControl_Wave1 > Grid"] {
                set(strip, &[("Background", strips.clone()), ("BorderThickness", s("0"))]);
            }
            // The control around the tabs does not draw its own color.
            set("FileExplorerTabControl", &[("Background", none())]);
            set("TabView#TabView > Grid", &[("Background", none())]);
            set("Grid#TabContainerGrid", &[("Background", tabs)]);
            set("CommandBar#FileExplorerCommandBar", &[("Background", none())]);
            set("CommandBar#FileExplorerSecondaryCommandBar", &[("Background", none())]);
            for side in ["Left", "Right"] {
                set(&format!("Border#{side}BottomBorderLine"), &[("Visibility", s("Collapsed"))]);
            }
            // A tab is a soft pill instead of a folder tab.
            set("TabViewItem > Grid#LayoutRoot", &[("CornerRadius", small.to_string()), ("Margin", s("2,4,2,4"))]);
            set("TabViewItem > Grid#LayoutRoot > Grid#TabContainer", &[("CornerRadius", small.to_string()), ("BorderThickness", s("0"))]);
            set("Grid#PART_LayoutRoot", &[("CornerRadius", pill.to_string())]);
            set("AddressBarControl > Grid#PART_LayoutRoot", &[("Background", clear(t.field, solid.max(0.7))), ("CornerRadius", pill.to_string()), ("BorderThickness", s("1")), ("BorderBrush", line.clone())]);
            set("AutoSuggestBox#FileExplorerSearchBox > Grid#LayoutRoot > TextBox#TextBox > Grid > Border#BorderElement", &[("CornerRadius", pill.to_string())]);
            set("AppBarButton > Grid#Root > Border#AppBarButtonInnerBorder", &[("CornerRadius", small.to_string())]);
            // The tools beside the address, or none: a right click has them too.
            if has("no-tools") {
                set("CommandBarControl_Wave1", &[("Visibility", s("Collapsed"))]);
            } else if has("one-line") {
                set("CommandBarControl_Wave1", &[("Margin", s("0,-48,0,0")), ("Width", s("400")), ("HorizontalAlignment", s("Right")), ("VerticalAlignment", s("Top"))]);
                set("NavigationBarControl", &[("Margin", s("0,0,400,0"))]);
                set("CommandBar#FileExplorerSecondaryCommandBar", &[("Visibility", s("Collapsed"))]);
            }
            if has("no-lines") {
                set("AppBarSeparator", &[("Visibility", s("Collapsed"))]);
            }
            if has("center") && !has("one-line") {
                set("CommandBar#FileExplorerCommandBar", &[("HorizontalAlignment", s("Center"))]);
            }
            if has("no-labels") || has("one-line") {
                set("CommandBar#FileExplorerCommandBar > Grid#LayoutRoot > Grid#ContentRoot > Grid > ItemsControl#PrimaryItemsControl > ItemsPresenter > StackPanel > AppBarButton > Grid#Root > Grid#ContentRoot > TextBlock#TextLabel", &[("Visibility", s("Collapsed"))]);
            }
            for (path, edge) in [("Grid#DetailsViewControlRootGrid", "8,8,8,8"), ("Grid#HomeViewRootGrid", "0"), ("Grid#GalleryRootGrid", "0")] {
                set(path, &[("Background", hex(t.card)), ("Margin", s(edge))]);
            }
            set("StackPanel#DetailsViewThumbnail > Grid", &[("Background", none())]);
            if has("one-line") || has("no-tools") {
                all += "lift 48\n";
            }
            all += &format!("pane #191919 #{}\n", &hex(t.card)[3..]);
        }
        App::Settings => {
            set("RootPage > Grid#RootPageGrid", &[("Background", ground)]);
            set("TextBox#CommandSearchTextBox > Grid > Border#BorderElement", &[("CornerRadius", pill.to_string())]);
            set("NavigationViewItemPresenter > Grid#LayoutRoot", &[("CornerRadius", small.to_string())]);
            set("ListViewItemPresenter > EntityItem", &[("CornerRadius", r.to_string())]);
            if has("no-profile") {
                set("UserProfileControl#UserProfileControl", &[("Visibility", s("Collapsed"))]);
            }
            if has("no-tips") {
                set("AlignableContentControl#GroupMessage", &[("Visibility", s("Collapsed"))]);
            }
        }
        App::Notepad => {
            set("MainMenuBar > Grid#RootContainer", &[("Background", none())]);
            set("StatusBar > Grid", &[("Background", back.clone())]);
            set("StatusBar > Grid > Grid#RootGrid", &[("Background", none())]);
            set("TabViewItem > Grid#LayoutRoot", &[("CornerRadius", small.to_string()), ("Margin", s("2,4,2,4"))]);
            set("TabViewItem > Grid#LayoutRoot > Grid#TabContainer", &[("CornerRadius", small.to_string()), ("BorderThickness", s("0"))]);
            for side in ["Left", "Right"] {
                set(&format!("Border#{side}BottomBorderLine"), &[("Visibility", s("Collapsed"))]);
            }
            if has("no-format") {
                set("Grid#FormattingToolbarContainer", &[("Visibility", s("Collapsed"))]);
            }
            if has("no-ai") {
                set("Grid#CowriterButtonContainer", &[("Visibility", s("Collapsed"))]);
            }
            all += &format!("page #272727 #{}\n", &hex(t.card)[3..]);
        }
        App::Calculator => {
            set("MainPage#PageRoot > Grid", &[("Background", ground)]);
            let round = if has("round-keys") { 40 } else { r };
            // The theme's color is for what calculates, as on a real one.
            set("CalculatorButton", &[("CornerRadius", round.to_string()), ("Margin", s("2"))]);
            if has("colored") {
                for name in ["divideButton", "multiplyButton", "minusButton", "plusButton"] {
                    set(&format!("CalculatorButton#{name}"), &[("Background", clear(t.accent, 0.2)), ("Foreground", hex(t.accent))]);
                }
            }
            if has("no-memory") {
                set("Grid#MemoryPanel", &[("Visibility", s("Collapsed"))]);
            }
        }
        App::Tasks => {
            set("NavigationViewItemPresenter > Grid#LayoutRoot", &[("CornerRadius", small.to_string())]);
            all += &format!("pane #191919 #{}\n", &hex(t.card)[3..]);
        }
    }
    let _ = card;
    all
}

// ---- Getting it there.

const EAR: PCWSTR = w!("RustPaperSkin3");
const CLASS: GUID = GUID::from_u128(0x2f6a1be4_93c7_4d55_8a10_c4e9b27d0a31);

/// The look the user chose for a program, if it is to have one.
pub fn wear(l: &Looks, exe: &str) -> Option<(Palette, Wear)> {
    l.on.iter().find(|a| rules::same(a, exe))?;
    let w = l.wears.iter().find(|w| rules::same(&w.app, exe)).unwrap_or(&l.wear).clone();
    let mut p = theme::palette(&w.theme).or_else(|| theme::palette("graphite"))?;
    if let Some(c) = colors::parse(&w.accent) {
        p = p.with(c);
    }
    Some((p, w))
}

/// Whether it is not known yet whose window this is: the app comes into the
/// frame that Windows lends it a moment later.
pub fn unknown(h: HWND) -> bool {
    let name = rules::name(h);
    name.is_empty() || name.eq_ignore_ascii_case("ApplicationFrameHost.exe")
}

/// The ones that can be changed at all.
pub fn known(exe: &str) -> bool {
    App::of(exe).is_some() || exe.eq_ignore_ascii_case("Discord.exe")
}

/// A program that is changed from inside, and the process that draws it.
pub fn inside(h: HWND) -> Option<(App, u32)> {
    let app = App::of(&rules::name(h))?;
    let (mut process, mut class) = (0, [0u16; 40]);
    unsafe {
        let n = GetClassNameW(h, &mut class) as usize;
        let class = String::from_utf16_lossy(&class[..n]);
        // Windows lends some of them a frame.
        let at = if class == "ApplicationFrameWindow" { FindWindowExW(Some(h), None, w!("Windows.UI.Core.CoreWindow"), None).ok()? } else { h };
        if app == App::Explorer && class != "CabinetWClass" {
            return None;
        }
        GetWindowThreadProcessId(at, Some(&mut process));
    }
    (process != 0).then_some((app, process))
}

static WORK: Mutex<Option<Sender<(App, u32, String)>>> = Mutex::new(None);
static SENT: Mutex<Option<HashMap<u32, (App, String)>>> = Mutex::new(None);

/// A window of such a program is there, or what the user wants has changed.
/// Cheap if that is known already.
pub fn follow(app: App, process: u32, look: Option<&(Palette, Wear)>) {
    let owner = unsafe { FindWindowW(crate::ui::CONTROL_CLASS, None) }.unwrap_or_default().0 as isize;
    let text = spec(app, look.map(|(p, w)| (p, w)), owner);
    {
        let mut sent = SENT.lock().unwrap();
        let sent = sent.get_or_insert_default();
        let had = sent.get(&process);
        if had.is_some_and(|h| h.1 == text) || had.is_none() && look.is_none() {
            return;
        }
        sent.insert(process, (app, text.clone()));
        if sent.len() > 64 {
            sent.retain(|p, _| alive(*p));
        }
    }
    let mut work = WORK.lock().unwrap();
    let send = work.get_or_insert_with(|| {
        let (send, asked) = channel();
        crate::load::spawn(move || run(asked));
        send
    });
    let _ = send.send((app, process, text));
}

fn alive(process: u32) -> bool {
    unsafe {
        let Ok(p) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE, false, process) else { return false };
        let on = WaitForSingleObject(p, 0) == WAIT_TIMEOUT;
        let _ = CloseHandle(p);
        on
    }
}

fn run(asked: Receiver<(App, u32, String)>) {
    for (app, process, text) in asked {
        let start = Instant::now();
        match enter(app, process).and_then(|_| tell(process, &text)) {
            Ok(n) => log::debug!("{app:?} has its look, {n} windows, {:?}", start.elapsed()),
            Err(e) => {
                // The next window of it may ask again.
                SENT.lock().unwrap().get_or_insert_default().remove(&process);
                log::warn!("{app:?} keeps its own look: {e:#}");
            }
        }
    }
}

/// Where our library listens in that process: one for each thread with windows.
fn ears(process: u32) -> Vec<HWND> {
    let (mut all, mut last) = (Vec::new(), None);
    while let Ok(h) = unsafe { FindWindowExW(Some(HWND_MESSAGE), last, EAR, None) } {
        let mut of = 0;
        unsafe { GetWindowThreadProcessId(h, Some(&mut of)) };
        if of == process {
            all.push(h);
        }
        last = Some(h);
    }
    all
}

fn tell(process: u32, text: &str) -> Result<usize> {
    let all = ears(process);
    for h in &all {
        let d = COPYDATASTRUCT { dwData: 0, cbData: text.len() as u32, lpData: text.as_ptr() as _ };
        unsafe { SendMessageTimeoutW(*h, WM_COPYDATA, WPARAM(0), LPARAM(&d as *const _ as isize), SMTO_ABORTIFHUNG, 2000, None) };
    }
    if all.is_empty() {
        bail!("it does not listen");
    }
    std::thread::sleep(Duration::from_millis(60));
    for h in &all {
        let mut wrong = 0;
        unsafe { SendMessageTimeoutW(*h, WM_APP + 2, WPARAM(0), LPARAM(0), SMTO_ABORTIFHUNG, 1000, Some(&mut wrong)) };
        if wrong != 0 {
            log::debug!("a part of it was refused: step {} with {:#010x}", wrong >> 32, wrong as u32);
        }
    }
    Ok(all.len())
}

/// The file of a library in another process.
fn library_of(process: u32, name: &str) -> Option<String> {
    use windows::Win32::System::ProcessStatus::*;
    unsafe {
        let p = OpenProcess(PROCESS_QUERY_INFORMATION | PROCESS_VM_READ, false, process).ok()?;
        let (mut all, mut size) = (vec![HMODULE::default(); 1024], 0);
        let ok = EnumProcessModules(p, all.as_mut_ptr(), (all.len() * 8) as u32, &mut size).is_ok();
        all.truncate(if ok { size as usize / 8 } else { 0 });
        let found = all.iter().find_map(|m| {
            let mut path = [0u16; 1024];
            let n = GetModuleFileNameExW(Some(p), Some(*m), &mut path) as usize;
            let path = String::from_utf16_lossy(&path[..n]);
            path.rsplit('\\').next().is_some_and(|f| f.eq_ignore_ascii_case(name)).then_some(path)
        });
        let _ = CloseHandle(p);
        found
    }
}

/// Have the XAML of that process load our library.
fn enter(app: App, process: u32) -> Result<()> {
    if !ears(process).is_empty() {
        return Ok(());
    }
    type Initialize = unsafe extern "system" fn(PCWSTR, u32, PCWSTR, PCWSTR, GUID, PCWSTR) -> HRESULT;
    let ours = shell::library()?;
    if !admin::on() {
        // Programs from the Store may only read what is theirs or for all.
        let _ = std::process::Command::new("icacls").arg(&ours).args(["/grant", "*S-1-15-2-1:(RX)", "*S-1-15-2-2:(RX)"]).creation_flags(CREATE_NO_WINDOW.0).output();
    }
    let ours = HSTRING::from(ours.as_os_str());
    let (file, connection) = if app.newer() { ("Microsoft.Internal.FrameworkUdk.dll", "WinUIVisualDiagConnection") } else { ("Windows.UI.Xaml.dll", "VisualDiagConnection") };
    let mut wrong = HRESULT(0);
    // It may have just been opened.
    for _ in 0..25 {
        if !alive(process) {
            bail!("it is closed already");
        }
        if let Some(path) = library_of(process, file) {
            unsafe {
                let xaml = LoadLibraryExW(&HSTRING::from(path), None, LOAD_WITH_ALTERED_SEARCH_PATH)?;
                let f = GetProcAddress(xaml, s!("InitializeXamlDiagnosticsEx")).context("this Windows cannot do that")?;
                let f: Initialize = std::mem::transmute(f);
                for i in 1..50 {
                    let name = HSTRING::from(format!("{connection}{i}"));
                    wrong = f(PCWSTR(name.as_ptr()), process, PCWSTR::null(), PCWSTR(ours.as_ptr()), CLASS, PCWSTR::null());
                    if wrong != HRESULT::from_win32(ERROR_NOT_FOUND.0) {
                        break;
                    }
                }
                let _ = FreeLibrary(xaml);
            }
            if wrong.is_ok() {
                for _ in 0..60 {
                    if !ears(process).is_empty() {
                        return Ok(());
                    }
                    std::thread::sleep(Duration::from_millis(25));
                }
            }
        }
        std::thread::sleep(Duration::from_millis(120));
    }
    bail!("it did not let us in, {wrong:?}")
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: [App; 5] = [App::Explorer, App::Tasks, App::Settings, App::Notepad, App::Calculator];

    #[test]
    fn knows_the_apps() {
        assert_eq!(App::of("Explorer.EXE"), Some(App::Explorer));
        assert_eq!(App::of("Discord.exe"), None);
    }

    #[test]
    fn every_line_can_be_read_over_there() {
        let p = crate::theme::palette("nord").unwrap();
        for app in ALL {
            let s = spec(app, Some((&p, &Wear::default())), 7);
            assert!(s.len() < 1 << 18, "{app:?} {}", s.len());
            assert!(s.contains("\nowner 7\n"));
            for l in s.lines().skip(1) {
                assert!(["owner ", "colors ", "set ", "pane ", "page "].iter().any(|k| l.starts_with(k)), "{l}");
            }
            // XAML does not take a name twice.
            let book = s.lines().find(|l| l.starts_with("colors ")).unwrap();
            let half = &book[..book.find("x:Key=\"Light\"").unwrap()];
            let mut names: Vec<_> = half.split("x:Key=\"").skip(1).map(|n| n.split('"').next().unwrap()).collect();
            let many = names.len();
            names.sort();
            let twice: Vec<_> = names.windows(2).filter(|w| w[0] == w[1]).map(|w| w[0]).collect();
            assert!(twice.is_empty(), "{twice:?} of {many}");
        }
    }

    #[test]
    fn nothing_is_left_without_a_look() {
        assert_eq!(spec(App::Notepad, None, 3), "newer\nowner 3\n");
    }

    /// `RP_APP=explorer.exe RP_THEME=nord RP_WEAR='{"round":12}' RP_OUT=file cargo test writes_a_look -- --ignored`
    #[test]
    #[ignore]
    fn writes_a_look() {
        let var = |n: &str| std::env::var(n).unwrap_or_default();
        let wear: Wear = serde_json::from_str(&var("RP_WEAR")).unwrap_or_default();
        let p = crate::theme::palette(&var("RP_THEME")).unwrap();
        std::fs::write(var("RP_OUT"), spec(App::of(&var("RP_APP")).unwrap(), Some((&p, &wear)), 0)).unwrap();
    }

    /// Dresses the windows of `RP_PID`, like RustPaper does it itself:
    /// `RP_PID=1 RP_WEAR='{"theme":"onyx"}' cargo test dresses_windows -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn dresses_windows() {
        let (only, wear): (u32, Wear) = (std::env::var("RP_PID").unwrap().parse().unwrap(), serde_json::from_str(&std::env::var("RP_WEAR").unwrap()).unwrap());
        unsafe extern "system" fn each(h: HWND, out: LPARAM) -> windows_core::BOOL {
            unsafe { (*(out.0 as *mut Vec<HWND>)).push(h) };
            true.into()
        }
        let mut all = Vec::<HWND>::new();
        unsafe { EnumWindows(Some(each), LPARAM(&mut all as *mut _ as isize)).unwrap() };
        for h in all {
            let Some((app, process)) = inside(h).filter(|i| i.1 == only) else { continue };
            let l = Looks { on: vec![rules::name(h)], wear: wear.clone(), wears: Vec::new() };
            let start = Instant::now();
            let (p, w) = super::wear(&l, &rules::name(h)).unwrap();
            let owner = unsafe { FindWindowW(crate::ui::CONTROL_CLASS, None) }.unwrap_or_default().0 as isize;
            let got = enter(app, process).and_then(|_| tell(process, &spec(app, Some((&p, &w)), owner)));
            println!("{app:?} {process}: {got:?} in {:?}", start.elapsed());
        }
    }
}
