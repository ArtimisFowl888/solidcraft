"""Turn a SolidCraft source tree into WindCAD, just before a build.

The name and icon are applied here, at build time, and are not committed to SolidCraft's own files,
so taking in upstream changes never conflicts over them. Each edit names the exact text it expects:
when upstream changes that text, this fails and says which edit to update.

    python packaging/windcad/brand.py        # rewrites the checkout in place
"""

import json
import pathlib
import shutil
import sys

sys.dont_write_bytecode = True  # leave no __pycache__ in the checkout
import mark  # noqa: E402

ROOT = pathlib.Path(__file__).resolve().parents[2]
OLD, NEW = "SolidCraft", "WindCAD"
# Messages that mean the SolidCraft project itself (its Discord and donation links).
KEEP = ("links.",)
# Their short English labels say whose Discord and donations they are.
LINKS = {
    "links.kofi_button": "Donate to SolidCraft",
    "links.kofi_label": "Support SolidCraft on Ko-fi",
    "links.kofi_name": "Donate to SolidCraft on Ko-fi",
    "links.discord_label": "Join the SolidCraft Discord",
    "links.discord_menu": "Join the SolidCraft Discord…",
    "links.discord_name": "Join the SolidCraft Discord",
}
DESCRIPTION = "Open-source parametric 3D CAD in Rust. Licensed MIT OR Apache-2.0."


def edit(path, old, new, count=1):
    """Replace `old` with `new` in `path`, where it must appear exactly `count` times."""
    file = ROOT / path
    # A Windows checkout may have CRLF line ends.
    text = file.read_bytes().decode("utf-8").replace("\r\n", "\n")
    found = text.count(old)
    if found != count:
        sys.exit(f"brand.py: {path}: expected {count} of {old!r}, found {found}. Update this edit.")
    file.write_bytes(text.replace(old, new).encode("utf-8"))


def between(path, start, end, new):
    """Replace from `start` up to and including `end` with `new`."""
    file = ROOT / path
    text = file.read_bytes().decode("utf-8").replace("\r\n", "\n")
    if text.count(start) != 1:
        sys.exit(f"brand.py: {path}: expected one {start!r}. Update this edit.")
    begin = text.index(start)
    stop = text.find(end, begin)
    if stop < 0:
        sys.exit(f"brand.py: {path}: no {end!r} after {start!r}. Update this edit.")
    file.write_bytes((text[:begin] + new + text[stop + len(end):]).encode("utf-8"))


def rename_messages():
    """Rename the app in every message catalogue. Returns English texts the code looks up by text."""
    looked_up = set()

    def walk(messages, english):
        for key, value in messages.items():
            if isinstance(value, dict):  # assets/locales/pending: {"<locale>": {...}}
                walk(value, key == "en")
            elif OLD in value and not key.startswith(KEEP):
                if english and key != value:
                    looked_up.add(value)
                messages[key] = value.replace(OLD, NEW)

    for folder in ("assets/locales", "assets/locales/pending", "crates/ui-text/locales"):
        for file in sorted((ROOT / folder).glob("*.json")):
            text = file.read_bytes().decode("utf-8")
            if OLD not in text:
                continue
            messages = json.loads(text)
            walk(messages, file.stem == "en")
            file.write_bytes((json.dumps(messages, ensure_ascii=False, indent=2) + "\n").encode("utf-8"))
    return looked_up


def rename_looked_up(texts):
    """Code that finds a message by its English text must ask for the renamed text."""
    literals = {json.dumps(t, ensure_ascii=False): json.dumps(t.replace(OLD, NEW), ensure_ascii=False) for t in texts}
    for file in (ROOT / "crates/ui-egui/src").rglob("*.rs"):
        text = file.read_bytes().decode("utf-8")
        if OLD not in text:
            continue
        changed = text
        for old, new in literals.items():
            changed = changed.replace(old, new)
        if changed != text:
            file.write_bytes(changed.encode("utf-8"))


def rename_code():
    ui = "crates/ui-egui/src"
    app = "apps/solidcraft/src/lib.rs"
    edit(f"{ui}/view_windows.rs", 'Some("SolidCraft")', 'Some("WindCAD")')
    edit(f"{ui}/view_windows.rs", 'viewport("SolidCraft",', 'viewport("WindCAD",')
    edit(f"{ui}/view_window_drag.rs", '.with_title("SolidCraft")', '.with_title("WindCAD")')
    edit(f"{ui}/toolbar.rs", 'name: "SolidCraft",\n                leading:', 'name: "WindCAD",\n                leading:')
    edit(f"{ui}/starting.rs", '"SolidCraft", FontId', '"WindCAD", FontId')
    edit(f"{ui}/documents.rs", 'Some(kernel) => format!("SolidCraft ({kernel})"),', 'Some(kernel) => format!("WindCAD ({kernel})"),')
    edit(f"{ui}/documents.rs", 'None => "SolidCraft".into(),', 'None => "WindCAD".into(),')
    edit(f"{ui}/help.rs", DESCRIPTION, "Based on SolidCraft. " + DESCRIPTION)
    edit(app, 'viewport("SolidCraft", APP_ID', 'viewport("WindCAD", APP_ID')
    edit(app, '"SolidCraft could not start"', '"WindCAD could not start"')
    edit(app, '"SolidCraft could not open its window', '"WindCAD could not open its window')
    res = "apps/solidcraft/build/windows_res.rs"
    edit(res, '("FileDescription", "SolidCraft, parametric 3D CAD")', '("FileDescription", "WindCAD, parametric 3D CAD")')
    edit(res, '("ProductName", "SolidCraft")', '("ProductName", "WindCAD")')


def own_releases_only():
    """SolidCraft's updater and usage statistics belong to SolidCraft: WindCAD has neither."""
    edit("crates/ui-egui/src/update.rs", 'pub const STORE_BUILD: bool = cfg!(feature = "mas");', "pub const STORE_BUILD: bool = true;")
    edit("apps/solidcraft/Cargo.toml", '"profile", "usage-stats", ', '"profile", ')


def label_links():
    for catalogue in ("assets/locales/en.json", "assets/locales/en-GB.json"):
        file = ROOT / catalogue
        messages = json.loads(file.read_bytes().decode("utf-8"))
        if catalogue.endswith("/en.json"):
            missing = [key for key in LINKS if key not in messages]
            if missing:
                sys.exit(f"brand.py: {catalogue}: no {missing}. Update LINKS.")
        messages.update({key: text for key, text in LINKS.items() if key in messages})
        file.write_bytes((json.dumps(messages, ensure_ascii=False, indent=2) + "\n").encode("utf-8"))


def no_bug_reports():
    """Problems in this build must not reach SolidCraft's maintainers, so it files no reports."""
    # The same switch an organisation's AllowProblemReports=0 policy throws, for every way in.
    edit(
        "crates/ui-egui/src/policy.rs",
        "self.mandatory.allowed.get(feature) != Some(&false)\n",
        'feature != "problem_reports" && self.mandatory.allowed.get(feature) != Some(&false)\n',
    )
    # And no button in the title bar or entry in the Help menu.
    edit("crates/ui-kit/src/app_bar_layout.rs", 'slots.push(Item::new("report", Zone::End, &report, 40));', "let _ = report;")
    edit("crates/ui-egui/src/help.rs", '"updates" => !crate::update::STORE_BUILD,\n', '"updates" => !crate::update::STORE_BUILD,\n        "report" => false,\n')


def rust_points(points):
    return ", ".join(f"({x:.1f}, {y:.1f})" for x, y in points)


def swap_icon():
    ico = pathlib.Path(__file__).with_name("windcad.ico")
    for name in ("solidcraft.ico", "solidcraft-executable.ico"):
        shutil.copyfile(ico, ROOT / "assets/icons/app/windows/exports" / name)
    (ROOT / "assets/branding/logo/solidcraft-mark.svg").write_bytes(mark.svg().encode("utf-8"))

    # The window's icon.
    faces = []
    for outline, a, b in mark.FACES:
        xs, ys = [x for x, _ in outline], [y for _, y in outline]
        faces.append(
            f"    Face {{\n        outline: &[{rust_points(outline)}],\n"
            f"        from: (({min(xs):.1f}, {min(ys):.1f}), {list(a)}),\n"
            f"        to: (({max(xs):.1f}, {max(ys):.1f}), {list(b)}),\n    }},\n"
        )
    bounds = ", ".join(f"{v:.1f}" for v in mark.BOUNDS)
    path = "crates/viewport/src/app_icon.rs"
    between(path, "const FACES: [Face; ", "\n];\n", f"const FACES: [Face; {len(faces)}] = [\n{''.join(faces)}];\n")
    between(path, "const BOUNDS: (f32, f32, f32, f32) = ", ";", f"const BOUNDS: (f32, f32, f32, f32) = ({bounds});")

    # The mark on the application bar: its own colours there, one ink as a silhouette.
    cx, cy = mark.CENTRE
    draws = "".join(
        f"    face(if edges {{ Color32::from_rgb({a[0]}, {a[1]}, {a[2]}) }} else {{ ink }}, &[{rust_points(outline)}]);\n"
        for outline, a, _ in mark.FACES
    )
    between(
        "crates/look/src/glyphs.rs",
        "fn brand_mark_styled(",
        "\n}\n",
        "fn brand_mark_styled(p: &egui::Painter, c: Pos2, height: f32, colours: [Color32; 3], edges: bool) {\n"
        f"    let s = height / {mark.SIDE:.1f};\n"
        "    let [ink, _, _] = colours;\n"
        "    let face = |col: Color32, pts: &[(f32, f32)]| {\n"
        f"        let points = pts.iter().map(|&(x, y)| pos2(c.x + (x - {cx:.1f}) * s, c.y + (y - {cy:.1f}) * s)).collect();\n"
        "        p.add(egui::Shape::convex_polygon(points, col, Stroke::NONE));\n"
        "    };\n"
        f"{draws}}}\n",
    )


def main():
    looked_up = rename_messages()
    rename_code()
    rename_looked_up(looked_up)
    own_releases_only()
    no_bug_reports()
    label_links()
    swap_icon()
    print(f"WindCAD branding applied ({len(looked_up)} messages are also looked up by their text).")


if __name__ == "__main__":
    main()
