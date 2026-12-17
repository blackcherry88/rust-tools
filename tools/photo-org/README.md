# photo-org

Copies photos and videos into `yyyy/mm` folders, skipping files whose content is already there. Existing photos and videos are preserved.

```
Photos/
└── 2024/
    ├── 07/
    │   ├── .sha256.json
    │   ├── IMG_0001.jpg
    │   └── IMG_0001_1.jpg   # same name, different content
    └── 08/
        ├── .sha256.json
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
photo-org organize ~/Downloads/phone ~/Photos --save-every 25  # save indexes every 25 copies
photo-org organize ~/trip ~/Photos --timezone Asia/Tokyo  # folder dates in another zone
photo-org index ~/Photos --dry-run                        # scan and hash without saving
photo-org index ~/Photos                                  # update every .sha256.json
photo-org index ~/Photos/2024/07 --rebuild                # rehash a folder from scratch
```

`organize` searches the source recursively and skips hidden files and folders. It exits with an error if any file failed; the other files are still copied.

## How it works

**Folder date.** Read from the file's metadata (EXIF `DateTimeOriginal`, or the video's creation time). If there is none, the file's creation time is used, then its modified time. Each output line says which source was used.

**Time zone.** Folder dates are computed in `--timezone` (an IANA name, default `America/Los_Angeles`), never in the computer's own zone, so a library gives the same result on any machine. Timestamps that record an exact moment (UTC, or with an offset) are converted to that zone. EXIF times without a zone are the camera's clock reading and are used as is. Use the same zone every time you add to a library.

**File timestamps.** Each copy keeps the source file's modified time, and its creation time on macOS and Windows. They are copied unchanged; the folder date and time zone never affect them.

**Duplicates.** Two files are the same if their SHA-256 matches. `organize` checks byte size first: if no file in the target folder has the same size, a real run hashes the file while copying it in a single pass, and `--dry-run` skips hashing it unless another file of the same size appears. Duplicates are only checked within one date folder, not across the whole library. A different file with a name that's already taken gets a numbered suffix (`IMG_0001_1.jpg`).

## Signature files

`organize` updates the index in memory after each copy. By default, it saves all changed indexes after every **100 successful copies** across all months and saves any remaining changes at the end. Set `--save-every N` to any positive integer. Duplicates and failed copies do not count. A dry run never writes indexes.

Each folder has a `.sha256.json` index keyed by filename. Both `index` and `organize` reuse a destination file's SHA-256 when its byte size and exact modification time match the saved values. A change in either value triggers a fresh hash, even if the modification time moved backwards. Deleted files drop out of the index. An unchanged folder keeps its existing index.

```json
{
  "IMG_0001.jpg": {
    "sha256": "55c64d0fcd6f9d5f7c828093857e3fdfda68478bb4e9bd24d481ef391c7804e8",
    "checked_at": "2024-07-20T18:42:13.263449064Z",
    "modified_at": "2024-07-12T09:30:00Z",
    "size_bytes": 5
  }
}
```

`checked_at` records the last time the contents were hashed. `modified_at` records the file's modification time at that check. Both use UTC. A metadata-only check leaves `checked_at` unchanged. During `organize`, source files whose size matches an entry in the target folder are hashed before copying to check for duplicates; unique-size files are hashed in a single pass as they are copied (or skipped during `--dry-run` unless a size collision occurs).

**Upgrading from plain text.** The first run hashes each file in the folders it visits to create the JSON indexes. Old `.sha256` files are left untouched and will become stale. The JSON format cannot be read by `shasum -c`.

**When to rebuild.** An edit that preserves both byte size and modification time can go undetected. Run `photo-org index ~/Photos --rebuild` to recompute all hashes. This also replaces unreadable JSON indexes. A normal run reports malformed JSON and leaves it in place.

## Supported files

Photos: `jpg jpeg png heic heif avif webp gif tif tiff dng cr2 cr3 nef arw raf orf rw2`
Videos: `mp4 mov m4v 3gp avi mkv mts m2ts`

Matched by extension, case-insensitively.
