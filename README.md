# <img src="assets/logo.png" width="24"> img-ab

Fast desktop image A/B comparison tool. A native rewrite of img-ab in Rust (egui + wgpu).

## Install

Download `img-ab-setup-x64.exe` from the [latest release](https://github.com/the-database/img-ab/releases/latest) and run it. It installs for your user only, with no admin prompt, and adds img-ab to the Start menu and the Send To menu. If the old img-ab (0.0.17 or earlier) is installed, the installer removes it and moves its shortcuts to the new version.

For a portable copy, download `img-ab-windows-x64.exe` and run it from anywhere.

img-ab checks for updates when it starts. When a new version is out, a notice appears in the top right; **Update and restart** installs it and reopens what you had open. Right-click the view to check by hand or to turn the check off.

## Starting a comparison

- **Drag and drop** images or folders onto the window or onto `img-ab.exe`.
- **Send To:** select files or folders and choose Send to > img-ab. The installer adds this; for the portable copy, press Win+R, run `shell:sendto`, and put a shortcut to `img-ab.exe` there. A second launch hands its files to the window that's already open.
- **Command line:** `img-ab.exe image1.png image2.png ...` or `img-ab.exe folderA folderB ...`
- **Ctrl+O / Ctrl+Shift+O** open images or folders.

What you drop decides what is compared:

| Dropped | Sources | Comparisons |
| --- | --- | --- |
| Images | each image | one |
| Several folders | each folder | files with the **same name** in each folder (or the **Nth file** of each folder; press `M` to switch) |
| One folder of slow.pics images | each source name in the file names | one per frame (shared file-name prefix) |
| One folder | the folder | one per image |

When a folder has no image for a comparison, that source shows as **missing**. The other images stay where they are; nothing shifts.

The navigator at the bottom shows where you are:
- which comparison you're on, plus a slider to scrub through them
- each source with its position in its folder (e.g. `37/118`) or `missing`
- which source is A and which is B

When matching by position and the file names differ, the navigator shows a warning. `L` opens a list of every comparison with a filter box and a dot for each source that has an image. Folders are watched, so images that appear or change (an upscaler still running, say) show up on their own.

Images are scaled to the tallest image's height, so a 1× source lines up with a 4× output. 100% zoom means one image pixel per physical screen pixel.

## What it remembers

- Whether it was fullscreen, and where the window was, including the monitor. If that monitor is gone, the window opens on one that's there.
- The view mode, sampling, checkerboard, difference gain, and which panels are shown.
- The last zoom you picked with `Q`, `R`, `T` or `Z`: new comparisons start with it.
- Whether you last matched folders by name or by position. Folders that share no file names are still matched by position.
- The last 10 comparisons, listed on the empty screen and under **Open recent** in the right-click menu. Opening one returns to the image, A/B choice and matching you left it with. **Clear this list** in the same menu removes them.

## Keys

Press `H` in the app for this list.

| Key | Action |
| --- | --- |
| `H` | Show/hide help |
| `1-9` | Select image (overlay) / left image A (slider) |
| `Ctrl+1-9` | Select right image B |
| Left / Right | Previous / next image A (Shift: image B) |
| Space (hold) | Show image B while held |
| Up / Down, PgUp / PgDn | Previous / next comparison |
| Home / End | First / last comparison |
| `L` | Comparison list |
| `M` | Change how folders are matched |
| `I` | Show/hide info and navigator |
| `A` | Toggle overlay / slider mode |
| `X` | Difference mode, \|A − B\| (`[` `]` change the gain) |
| `G` | Grid mode: all images side by side |
| `Q` | Zoom 100% |
| `W` / `E` | Zoom out / in |
| Mouse wheel | Zoom at cursor |
| Drag | Pan |
| Double-click | Toggle 100% / fit to window |
| `R` / `T` / `Z` | Fit to width / height / window |
| `Y` | Nearest neighbor / smooth sampling |
| `K` | Checkerboard behind transparency |
| Shift (hold) | Freeze the slider |
| `S` | Capture the view of every image |
| `Shift+S` | Export every image at full canvas size |
| `D` / `Shift+D` | Copy all images / image A to the copies folder |
| `Ctrl+C` | Copy image A to the clipboard |
| `F5` | Re-read folders from disk |
| Delete | Remove source A |
| `F` / F11 | Toggle fullscreen |
| `C` | Clear comparison |
| Esc | Close help or menu, else exit |

Captures go to `Pictures/img-ab/captures` and copies to `Pictures/img-ab/copies/<folder>`.

## Formats

PNG (8/16-bit), JPEG, WebP, GIF (first frame), BMP, TIFF, TGA, QOI, EXR, HDR, DDS, ICO, PNM, and JPEG XL. Pixels are shown as stored, with no color management. The readout at the bottom shows the value under the cursor at the file's own precision.

## Build

With Rust 1.100 or newer:

```
cargo build --release
```

`cargo run --release --example make_testset -- <dir>` writes a synthetic test set: several folders with gaps, a 4× upscale, gray, 16-bit, alpha, a corrupt file, and a slow.pics-style folder.

The installer is built with [Inno Setup 6](https://jrsoftware.org/isinfo.php): `ISCC.exe /DAppVersion=0.1.0 installer\img-ab.iss`. To release, set the version in `Cargo.toml` and push a tag `vX.Y.Z`; the release workflow builds a draft release with the installer and the exe.
