# photo-org

Copies photos and videos into `yyyy-mm-dd` folders, skipping files whose content is already there. Nothing in the destination is ever overwritten or deleted.

```
Photos/
├── 2024-07-02/
│   ├── .sha256
│   ├── IMG_0001.jpg
│   └── IMG_0001_1.jpg   # same name, different content
└── 2024-07-03/
    ├── .sha256
    └── clip.mov
```

## Install

```sh
cargo install --path tools/photo-org
```

## Usage

```sh
photo-org organize ~/Downloads/phone ~/Photos --dry-run   # preview, change nothing
photo-org organize ~/Downloads/phone ~/Photos             # copy
photo-org organize ~/trip ~/Photos --timezone Asia/Tokyo  # folder dates in another zone
photo-org index ~/Photos                                  # create/update every .sha256
photo-org index ~/Photos/2024-07-31 --rebuild             # rehash a folder from scratch
```

`organize` searches the source recursively and skips hidden files and folders. It exits with an error if any file failed; the other files are still copied.

## How it works

**Folder date.** Read from the file's metadata (EXIF `DateTimeOriginal`, or the video's creation time). If there is none, the file's creation time is used, then its modified time. Each output line says which source was used.

**Time zone.** Folder dates are computed in `--timezone` (an IANA name, default `America/Los_Angeles`), never in the computer's own zone, so a library gives the same result on any machine. Timestamps that record an exact moment (UTC, or with an offset) are converted to that zone. EXIF times without a zone are the camera's clock reading and are used as is. Use the same zone every time you add to a library.

**File timestamps.** Each copy keeps the source file's modified time, and its creation time on macOS and Windows. They are copied unchanged; the folder date and time zone never affect them.

**Duplicates.** Two files are the same if their SHA-256 matches. Duplicates are only checked within one date folder, not across the whole library. A different file with a name that's already taken gets a numbered suffix (`IMG_0001_1.jpg`).

**Signature files.** Each date folder has a `.sha256` file in `sha256sum` format, so you can check it with:

```sh
cd ~/Photos/2024-07-31 && shasum -a 256 -c .sha256
```

`organize` and `index` create the file if it is missing and keep it in step with the folder: files not yet listed are hashed, and entries for deleted files are dropped. Listed files are not rehashed, so if you replace a file with new content under the same name, run `index --rebuild`.

## Supported files

Photos: `jpg jpeg png heic heif avif webp gif tif tiff dng cr2 cr3 nef arw raf orf rw2`
Videos: `mp4 mov m4v 3gp avi mkv mts m2ts`

Matched by extension, case-insensitively.
