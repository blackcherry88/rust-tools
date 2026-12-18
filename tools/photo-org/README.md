# photo-org

Copies photos and videos into `yyyy/mm` folders, skipping files whose content is already there. Existing photos and videos are preserved.

```
Photos/
└── 2024/
    ├── 07/
    │   ├── IMG_0001.jpg
    │   └── IMG_0001_1.jpg   # same name, different content
    └── 08/
        └── clip.mov
```

`organize` leaves existing `yyyy-mm` folders in place. It checks for duplicates only in the target `yyyy/mm` folder, so importing the same photos again can create a second copy.

## Install

```sh
cargo install --path tools/photo-org
```

## Usage

```sh
photo-org organize ~/Downloads/phone ~/Photos --dry-run   # preview, change nothing
photo-org organize ~/Downloads/phone ~/Photos             # copy
photo-org organize ~/trip ~/Photos --timezone Asia/Tokyo  # folder dates in another zone
photo-org organize ~/old ~/Photos --only jpg,jpeg,crw     # copy only these file types
```

`organize` searches the source recursively and skips hidden files and folders. It exits with an error if any file failed; the other files are still copied.

## How it works

**Choosing file types.** `--only` takes a comma-separated list of extensions and copies only files with those extensions. Matching ignores case and a leading dot, but is otherwise exact: `--only jpg` skips `.jpeg` files, so list both if you want both. Each extension must be a supported one (see below), so a typo stops the run before it starts. Skipped types are not counted in the summary. `--only` decides only which files are copied: duplicates are still checked against every file in the target folder, whatever its type.

**Folder date.** Read from the file's metadata (EXIF `DateTimeOriginal`, the capture time in a Canon CRW file, or the video's creation time). If there's no usable embedded date, `organize` uses the earlier of the filesystem creation and modification times. If only one is available, it uses that time. Each output line says which source was used.

**Time zone.** Folder dates are computed in `--timezone` (an IANA name, default `America/Los_Angeles`), never in the computer's own zone, so a library gives the same result on any machine. Timestamps that record an exact moment (UTC, or with an offset) are converted to that zone. EXIF times without a zone are the camera's clock reading and are used as is. Use the same zone every time you add to a library.

**File timestamps.** Each copy keeps the source file's modified time, and its creation time on macOS and Windows. They are copied unchanged; the folder date and time zone never affect them.

**Duplicates.** `organize` skips a file only when both its byte length and SHA-256 match a file in the target `yyyy/mm` folder, including files copied earlier in the same run. A different file with a name that's already taken gets a numbered suffix (`IMG_0001_1.jpg`).

Nothing is stored between runs. Each target folder is listed once per run, which reads only file sizes. A file is hashed only if the folder holds another file of the same size; that one is hashed then too. Every other file is hashed as it is copied, which saves a separate read. Since different photos rarely share an exact size, an import of new photos reads each one once and almost nothing already in the library. Re-importing photos you already have reads each duplicate and its match.

Folders from older versions may contain `.sha256.json` or `.sha256` index files. They are hidden, so `organize` ignores them; delete them whenever you like.

## Supported files

Photos: `jpg jpeg png heic heif avif webp gif tif tiff dng crw cr2 cr3 nef arw raf orf rw2`
Videos: `mp4 mov m4v 3gp avi mkv mts m2ts`

Matched by extension, case-insensitively. `crw` is the RAW format of Canon cameras from about 1999 to 2004 (EOS D30 to 300D). These cameras also wrote a `.thm` thumbnail next to each CRW file. `organize` does not copy `.thm` files.

## Design

[DESIGN.md](DESIGN.md) explains how `photo-org` is built and why: its goals and invariants, the module map, how duplicate detection works, and the key decisions and their costs. [spec/](spec/README.md) holds a Lean 4 model with machine-checked proofs of the guarantees listed there.
