//! The import list where what comes over depends on more than one entry or
//! file: InstaGibPlus crosshair layers left out, mouse axis binds that
//! change a fixed setting, a custom pack both folders have, and section
//! names that aren't ASCII.

use std::fs;
use std::path::PathBuf;

use super::plan::{self, Context, Plan, Reserved, Target};
use super::read::{read_folder, FolderError};
use crate::ut99::check::{Index, Known};
use crate::ut99::ini::IniDoc;
use crate::ut99::preset::SettingsFile;
use crate::ut99::switch::game_dir;

fn crosshairs() -> String {
    (0..20)
        .map(|i| format!("CrossHairs[{i}]=Botpack.CHair{}\r\n", i + 1))
        .collect()
}

fn target_user() -> String {
    format!(
        "[Engine.Input]\r\nMouseX=Axis aMouseX Speed=1.0\r\nMouseY=Axis aMouseY Speed=1.0\r\n\r\n\
         [Engine.PlayerPawn]\r\nMouseSensitivity=1.500000\r\nbInvertMouse=False\r\n\r\n\
         [Engine.HUD]\r\nCrosshair=0\r\n\r\n[Botpack.ChallengeHUD]\r\nCrosshairCount=20\r\n{}",
        crosshairs()
    )
}

const OFF: &str = "(Texture=\"\",OffsetX=0,Color=(R=0,G=0,B=0,A=0),bUse=False)";

/// This install's `InstaGibPlus.ini` with the factory `factory` and these
/// four layers.
fn target_igplus(factory: &str, layers: [&str; 4]) -> String {
    let layers: String = layers
        .iter()
        .enumerate()
        .map(|(i, l)| format!("CrosshairLayers[{i}]={l}\r\n"))
        .collect();
    format!(
        "[ClientSettings]\r\nsHitSound[0]=InstaGibPlusAssets_v2.HitSound\r\nsHitSound[1]=\r\n\
         bUseCrosshairFactory={factory}\r\nCrosshairPreset=0\r\n{layers}"
    )
}

struct Fx {
    _dir: tempfile::TempDir,
    root: PathBuf,
    old: PathBuf,
}

impl Fx {
    fn game(&self) -> PathBuf {
        game_dir(&self.root)
    }

    fn put(&self, path: &str, bytes: impl AsRef<[u8]>) {
        fs::write(self.game().join(path), bytes).unwrap();
    }

    fn put_old(&self, path: &str, bytes: impl AsRef<[u8]>) {
        fs::write(self.old.join(path), bytes).unwrap();
    }
}

/// An install with PG-shaped settings and factory off, and an other folder
/// with only its `UnrealTournament.ini`.
fn fixture() -> Fx {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("UnrealTournament99");
    let old = dir.path().join("OldUT");
    for folder in ["System", "Textures", "Sounds"] {
        fs::create_dir_all(game_dir(&root).join(folder)).unwrap();
        fs::create_dir_all(old.join(folder)).unwrap();
    }
    let fx = Fx {
        _dir: dir,
        root,
        old,
    };
    fx.put("System/User.ini", target_user());
    fx.put("System/UnrealTournament.ini", "[URL]\r\nName=Player\r\n");
    fx.put(
        "System/InstaGibPlus.ini",
        target_igplus("False", [OFF, OFF, OFF, OFF]),
    );
    fx.put_old(
        "System/UnrealTournament.ini",
        "[URL]\r\nProtocol=unreal\r\n",
    );
    fx
}

/// Every key of this install's files is one the build reads.
fn index_of(fx: &Fx) -> Index {
    let mut index = Index::default();
    for file in SettingsFile::ALL {
        let Ok(bytes) = fs::read(fx.game().join("System").join(file.name())) else {
            continue;
        };
        let doc = IniDoc::parse(&bytes);
        let sections: Vec<String> = doc.section_names().map(str::to_string).collect();
        for section in sections {
            for (key, value) in doc.entries(&section) {
                index.known.push(Known {
                    file,
                    section: section.clone(),
                    key: key.to_string(),
                    value: value.to_string(),
                });
            }
        }
    }
    index
}

fn plan_with(fx: &Fx, reserved: Option<&Reserved>) -> Plan {
    let index = index_of(fx);
    let old = read_folder(&fx.old, &fx.root).unwrap();
    let target = Target::load(&fx.game()).unwrap();
    plan::build(
        &old,
        &target,
        &Context {
            index: &index,
            reserved,
        },
    )
}

fn plan_of(fx: &Fx) -> Plan {
    plan_with(fx, Some(&Reserved::new([])))
}

fn row<'a>(plan: &'a Plan, id: &str) -> Option<&'a plan::Row> {
    plan.preview.rows().find(|r| r.id == id)
}

fn keys(row: &plan::Row) -> Vec<&str> {
    row.entries.iter().map(|e| e.key.as_str()).collect()
}

/// A pack defining the textures `textures` (no group) and the sounds
/// `sounds` (in group `(All)`).
fn pack(textures: &[&str], sounds: &[&str]) -> Vec<u8> {
    let mut exports: Vec<(i64, i32, &str)> = vec![(-5, 0, "(All)")];
    exports.extend(textures.iter().map(|t| (-3, 0, *t)));
    exports.extend(sounds.iter().map(|s| (-4, 1, *s)));
    super::package::tests::package(
        &[
            ("Core", "Package", 0, "Core"),
            ("Core", "Package", 0, "Engine"),
            ("Core", "Class", -2, "Texture"),
            ("Core", "Class", -2, "Sound"),
            ("Core", "Class", -1, "Package"),
        ],
        &exports,
    )
}

// ---- InstaGibPlus crosshair layers -------------------------------------------------

const IGPLUS_UNIT: &str = "unit:igplus_crosshair";

const NO_LAYER: &str = "InstaGibPlus crosshair is left out: none of its layers can come over, and without one the game shows no crosshair. This install's crosshair stays as it is.";

/// The other folder's `InstaGibPlus.ini`: the factory on and these layers.
fn old_layers(fx: &Fx, layers: &[&str]) {
    let layers: String = layers
        .iter()
        .enumerate()
        .map(|(i, l)| format!("CrosshairLayers[{i}]={l}\r\n"))
        .collect();
    fx.put_old(
        "System/InstaGibPlus.ini",
        format!("[ClientSettings]\r\nbUseCrosshairFactory=True\r\n{layers}"),
    );
}

#[test]
fn a_factory_whose_only_layer_is_nowhere_keeps_this_install_s_crosshair() {
    let fx = fixture();
    old_layers(&fx, &["(Texture=\"Gone.Ring\",bUse=True)"]);
    let plan = plan_of(&fx);
    assert!(row(&plan, IGPLUS_UNIT).is_none());
    assert_eq!(
        plan.preview.kept,
        [
            "IG+ crosshair layer 0 is left out: its file Gone is in neither this install nor the folder you picked.",
            NO_LAYER,
        ]
    );
}

#[test]
fn a_factory_whose_only_layer_is_a_pg_name_keeps_this_install_s_crosshair() {
    let fx = fixture();
    fx.put_old("Textures/CrossDot.utx", pack(&["Dot"], &[]));
    old_layers(&fx, &["(Texture=\"CrossDot.Dot\",bUse=True)"]);
    let plan = plan_of(&fx);
    assert!(row(&plan, IGPLUS_UNIT).is_none());
    assert_eq!(
        plan.preview.kept,
        [
            "IG+ crosshair layer 0 is left out: PG has a file of the same name as CrossDot.utx, so yours isn't copied.",
            NO_LAYER,
        ]
    );
}

#[test]
fn a_factory_whose_only_layer_waits_for_pg_s_files_keeps_this_install_s_crosshair() {
    let fx = fixture();
    fx.put_old("Textures/MyXHair.utx", pack(&["Dot"], &[]));
    old_layers(&fx, &["(Texture=\"MyXHair.Dot\",bUse=True)"]);
    let plan = plan_with(&fx, None);
    assert!(row(&plan, IGPLUS_UNIT).is_none());
    assert_eq!(
        plan.preview.kept,
        [
            "IG+ crosshair layer 0 is left out: its file MyXHair.utx can be copied only when PG's files are up to date. Try again later.",
            NO_LAYER,
        ]
    );
    // Once the content index is there, the layer and its pack come over.
    let plan = plan_of(&fx);
    let unit = row(&plan, IGPLUS_UNIT).unwrap();
    assert_eq!(keys(unit), ["bUseCrosshairFactory", "CrosshairLayers[0]"]);
    assert_eq!(unit.packs[0].name, "MyXHair.utx");
}

#[test]
fn one_layer_that_comes_over_is_enough() {
    let fx = fixture();
    fx.put_old("Textures/MyXHair.utx", pack(&["Dot"], &[]));
    old_layers(
        &fx,
        &[
            "(Texture=\"MyXHair.Dot\",bUse=True)",
            "(Texture=\"Gone.Ring\",bUse=True)",
        ],
    );
    let plan = plan_of(&fx);
    let unit = row(&plan, IGPLUS_UNIT).unwrap();
    assert!(unit.ticked);
    assert_eq!(keys(unit), ["bUseCrosshairFactory", "CrosshairLayers[0]"]);
    assert_eq!(
        unit.left_out,
        ["IG+ crosshair layer 1 is left out: its file Gone is in neither this install nor the folder you picked."]
    );
    assert!(!plan.preview.kept.iter().any(|k| k == NO_LAYER));
}

#[test]
fn a_layer_this_install_keeps_or_a_shape_counts_as_drawn() {
    // This install's own layer 1 is in use and stays: the factory has
    // something to draw.
    let fx = fixture();
    fx.put(
        "System/InstaGibPlus.ini",
        target_igplus(
            "False",
            [OFF, "(Texture=\"\",ScaleX=4,ScaleY=4,bUse=True)", OFF, OFF],
        ),
    );
    old_layers(&fx, &["(Texture=\"Gone.Ring\",bUse=True)"]);
    let plan = plan_of(&fx);
    let unit = row(&plan, IGPLUS_UNIT).unwrap();
    assert_eq!(keys(unit), ["bUseCrosshairFactory"]);
    assert_eq!(unit.left_out.len(), 1);

    // A shape layer names no pack and comes over.
    let fx = fixture();
    old_layers(
        &fx,
        &[
            "(Texture=\"Gone.Ring\",bUse=True)",
            "(Texture=\"\",Color=(R=0,G=255,B=0,A=255),Shape=1,Thickness=0,bUse=True)",
        ],
    );
    let plan = plan_of(&fx);
    let unit = row(&plan, IGPLUS_UNIT).unwrap();
    assert_eq!(keys(unit), ["bUseCrosshairFactory", "CrosshairLayers[1]"]);
    assert!(!plan.preview.kept.iter().any(|k| k == NO_LAYER));
}

#[test]
fn a_factory_on_with_no_layer_in_use_is_not_imported() {
    let fx = fixture();
    fx.put_old(
        "System/InstaGibPlus.ini",
        "[ClientSettings]\r\nbUseCrosshairFactory=True\r\nCrosshairPreset=2\r\n\
         CrosshairLayers[0]=(Texture=\"\",ScaleX=4,ScaleY=4,bUse=False)\r\n",
    );
    let plan = plan_of(&fx);
    assert!(row(&plan, IGPLUS_UNIT).is_none());
    assert_eq!(
        plan.preview.kept,
        ["InstaGibPlus crosshair is left out: in the folder you picked it is switched on with no layer in use, and with that the game shows no crosshair. This install's crosshair stays as it is."]
    );

    // The same layers with the factory off: imported as before.
    let fx = fixture();
    fx.put_old(
        "System/InstaGibPlus.ini",
        "[ClientSettings]\r\nbUseCrosshairFactory=False\r\nCrosshairPreset=2\r\n\
         CrosshairLayers[0]=(Texture=\"\",ScaleX=4,ScaleY=4,bUse=False)\r\n",
    );
    let plan = plan_of(&fx);
    let unit = row(&plan, IGPLUS_UNIT).unwrap();
    assert!(unit.ticked);
    assert_eq!(keys(unit), ["CrosshairPreset", "CrosshairLayers[0]"]);
    assert!(plan.preview.kept.is_empty());
}

#[test]
fn old_layers_that_switch_off_this_install_s_only_layer_are_not_imported() {
    // This install draws its layer 0; the other folder has no factory
    // setting and its layer 0 isn't in use.
    let fx = fixture();
    fx.put(
        "System/InstaGibPlus.ini",
        target_igplus(
            "True",
            ["(Texture=\"\",ScaleX=4,ScaleY=4,bUse=True)", OFF, OFF, OFF],
        ),
    );
    fx.put_old(
        "System/InstaGibPlus.ini",
        "[ClientSettings]\r\nCrosshairLayers[0]=(Texture=\"\",ScaleX=2,ScaleY=2,bUse=False)\r\n",
    );
    let plan = plan_of(&fx);
    assert!(row(&plan, IGPLUS_UNIT).is_none());
    assert_eq!(
        plan.preview.kept,
        ["InstaGibPlus crosshair is left out: its layers from the folder you picked leave no layer in use, and with that the game shows no crosshair. This install's crosshair stays as it is."]
    );
}

// ---- mouse axis binds ----------------------------------------------------------------

const MOUSE_UNIT: &str = "unit:mouse";
const PLAIN_X: &str = "Axis aMouseX Speed=2.0";
const PLAIN_Y: &str = "Axis aMouseY Speed=2.0";
const FIXED_X: &str = "Axis aMouseX Speed=2.0 | set WinDrv.WindowsClient UseRawHIDInput False";
const FIXED_Y: &str = "Axis aMouseY Speed=2.0 | set Engine.PlayerPawn MouseSmoothThreshold 0.07";

fn old_mouse(fx: &Fx, x: &str, y: &str) {
    fx.put_old(
        "System/User.ini",
        format!(
            "[Engine.Input]\r\nMouseX={x}\r\nMouseY={y}\r\n\r\n\
             [Engine.PlayerPawn]\r\nMouseSensitivity=3.000000\r\n"
        ),
    );
}

fn mouse_row(x: &str, y: &str) -> plan::Row {
    let fx = fixture();
    old_mouse(&fx, x, y);
    let plan = plan_of(&fx);
    let unit = row(&plan, MOUSE_UNIT).unwrap().clone();
    // The unit stays whole: the sensitivity comes with the axes.
    assert_eq!(keys(&unit), ["MouseSensitivity", "MouseX", "MouseY"]);
    unit
}

#[test]
fn a_mouse_axis_that_changes_a_fixed_setting_is_offered_unticked() {
    let unit = mouse_row(FIXED_X, PLAIN_Y);
    assert!(!unit.ticked);
    assert_eq!(
        unit.note.as_deref(),
        Some("The MouseX key changes a setting PG keeps fixed.")
    );

    let unit = mouse_row(PLAIN_X, FIXED_Y);
    assert!(!unit.ticked);
    assert_eq!(
        unit.note.as_deref(),
        Some("The MouseY key changes a setting PG keeps fixed.")
    );

    let unit = mouse_row(FIXED_X, FIXED_Y);
    assert!(!unit.ticked);
    assert_eq!(
        unit.note.as_deref(),
        Some("The MouseX and MouseY keys change a setting PG keeps fixed.")
    );
}

#[test]
fn plain_mouse_axes_are_offered_ticked() {
    let unit = mouse_row(PLAIN_X, PLAIN_Y);
    assert!(unit.ticked);
    assert_eq!(unit.note, None);
}

// ---- a custom pack both folders have -------------------------------------------------

fn old_hit_sound(fx: &Fx, value: &str) {
    fx.put_old(
        "System/InstaGibPlus.ini",
        format!("[ClientSettings]\r\nsHitSound[1]={value}\r\n"),
    );
}

const DIFFERS: &str = "Hit sound 1 is left out: this install's file MySounds.uax differs from the one in the folder you picked, and the launcher doesn't replace it.";

#[test]
fn a_custom_pack_with_other_bytes_and_the_same_object_keeps_this_install_s_value() {
    let fx = fixture();
    let ours = pack(&[], &["Ding", "Bell"]);
    fx.put("Sounds/MySounds.uax", &ours);
    fx.put_old("Sounds/MySounds.uax", pack(&[], &["Ding"]));
    old_hit_sound(&fx, "MySounds.(All).Ding");
    let plan = plan_of(&fx);
    assert!(row(&plan, "unit:hit_sounds").is_none());
    assert_eq!(plan.preview.kept, [DIFFERS]);
    assert!(plan.packs.is_empty());
    assert_eq!(
        fs::read(fx.game().join("Sounds/MySounds.uax")).unwrap(),
        ours
    );

    // The same for a crosshair, next to an entry that does come over.
    let fx = fixture();
    fx.put("Textures/MyXHair.utx", pack(&["Cross", "Dot"], &[]));
    fx.put_old("Textures/MyXHair.utx", pack(&["Cross"], &[]));
    fx.put_old(
        "System/User.ini",
        "[Botpack.ChallengeHUD]\r\nCrossHairs[3]=MyXHair.Cross\r\nCrossHairs[4]=MyXHair.Dot\r\n",
    );
    let plan = plan_of(&fx);
    let unit = row(&plan, "unit:crosshairs").unwrap();
    assert_eq!(keys(unit), ["CrossHairs[4]"]);
    assert_eq!(
        unit.left_out,
        ["Crosshair 3 is left out: this install's file MyXHair.utx differs from the one in the folder you picked, and the launcher doesn't replace it."]
    );
}

#[test]
fn a_custom_pack_with_the_same_bytes_is_a_normal_match() {
    let fx = fixture();
    fx.put("Sounds/MySounds.uax", pack(&[], &["Ding"]));
    fx.put_old("Sounds/MySounds.uax", pack(&[], &["Ding"]));
    old_hit_sound(&fx, "MySounds.(All).Ding");
    let plan = plan_of(&fx);
    let unit = row(&plan, "unit:hit_sounds").unwrap();
    assert_eq!(keys(unit), ["sHitSound[1]"]);
    assert!(unit.packs.is_empty() && unit.left_out.is_empty());
    assert!(plan.preview.kept.is_empty());
}

#[test]
fn only_a_custom_pack_holding_the_object_on_both_sides_is_compared() {
    // The other folder's pack lacks the object: the value never drew it
    // there, and here it draws this install's.
    let fx = fixture();
    fx.put("Sounds/MySounds.uax", pack(&[], &["Ding"]));
    fx.put_old("Sounds/MySounds.uax", pack(&[], &["Bell"]));
    old_hit_sound(&fx, "MySounds.(All).Ding");
    assert!(row(&plan_of(&fx), "unit:hit_sounds").is_some());

    // The game's own package of another patch, and a pack of PG's: this
    // install's file is the one meant.
    let stock: Vec<String> = (1..=20).map(|i| format!("CHair{i}")).collect();
    let stock: Vec<&str> = stock.iter().map(String::as_str).collect();
    let fx = fixture();
    fx.put("System/Botpack.u", pack(&stock, &[]));
    let more: Vec<&str> = stock.iter().copied().chain(["Extra"]).collect();
    fx.put_old("System/Botpack.u", pack(&more, &[]));
    fx.put("Textures/ZaxXHair.utx", pack(&["LGCross12"], &[]));
    fx.put_old("Textures/ZaxXHair.utx", pack(&["LGCross12", "Older"], &[]));
    fx.put_old(
        "System/User.ini",
        "[Botpack.ChallengeHUD]\r\nCrossHairs[0]=Botpack.CHair5\r\nCrossHairs[1]=ZaxXHair.LGCross12\r\n",
    );
    let plan = plan_of(&fx);
    let unit = row(&plan, "unit:crosshairs").unwrap();
    assert_eq!(keys(unit), ["CrossHairs[0]", "CrossHairs[1]"]);
    assert!(unit.left_out.is_empty());
}

// ---- section names that aren't ASCII ---------------------------------------------------

fn utf16(text: &str) -> Vec<u8> {
    let mut out = vec![0xFF, 0xFE];
    for unit in text.encode_utf16() {
        out.extend_from_slice(&unit.to_le_bytes());
    }
    out
}

/// One character per byte, as a Windows code page file holds it.
fn single_byte(text: &str) -> Vec<u8> {
    text.chars()
        .map(|c| u8::try_from(u32::from(c)).unwrap())
        .collect()
}

/// A folder holding only `System/User.ini` with `bytes`.
fn user_only(bytes: &[u8]) -> (tempfile::TempDir, PathBuf, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let old = dir.path().join("OldUT");
    let install = dir.path().join("Launcher");
    fs::create_dir_all(old.join("System")).unwrap();
    fs::create_dir_all(install.join("game/System")).unwrap();
    fs::write(old.join("System/User.ini"), bytes).unwrap();
    (dir, old, install)
}

fn read_user_only(bytes: &[u8]) -> Result<usize, FolderError> {
    let (_dir, old, install) = user_only(bytes);
    read_folder(&old, &install).map(|f| f.files.len())
}

#[test]
fn a_non_ascii_section_before_the_botpack_one_is_read() {
    let section = "ProfileÉquipe";
    // Byte 8 of the name falls inside its "É".
    assert!(!section.is_char_boundary(8));
    let text =
        format!("[{section}]\r\nName=Joueur\r\n\r\n[Botpack.ChallengeHUD]\r\nOpacity=10\r\n");
    for bytes in [text.clone().into_bytes(), utf16(&text), single_byte(&text)] {
        assert_eq!(read_user_only(&bytes), Ok(1));
    }
}

#[test]
fn a_non_ascii_section_in_another_game_s_folder_is_refused() {
    let text = "[ProfileÉquipe]\r\nName=Joueur\r\n\r\n[Engine.Input]\r\nF=Fire\r\n";
    for bytes in [text.as_bytes().to_vec(), utf16(text), single_byte(text)] {
        assert_eq!(read_user_only(&bytes), Err(FolderError::NoSettings));
    }
}
