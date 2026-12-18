# photo-org formal specification

A [Lean 4](https://lean-lang.org) model of `photo-org organize --local`, with machine-checked proofs that the design in [DESIGN.md](../DESIGN.md) is correct. It covers lazy size-first hashing, dry runs, and naming. It uses core Lean only; there are no dependencies.

```sh
cd tools/photo-org/spec
lake build        # checks every proof; succeeds only if all of them hold
```

No proof uses `sorry`. The only axioms are Lean's standard three (`propext`, `Classical.choice`, `Quot.sound`); `#print axioms` lists them.

## Files

| File | Contents |
|---|---|
| [Model.lean](PhotoOrgSpec/Model.lean) | The model: `Group`, `FolderContents`, `check`, `add`, `step`, `run`, `organize` |
| [Folder.lean](PhotoOrgSpec/Folder.lean) | One folder: lazy hashing is a faithful duplicate check |
| [Run.lean](PhotoOrgSpec/Run.lean) | A whole run: the guarantees users rely on |

## What is proved

**Assumption.** `Env.CollisionFree`: two files with the same size and the same SHA-256 have the same contents. This is the exact test the Rust code relies on. Results that don't depend on it are marked.

### One folder

| Theorem | Statement |
|---|---|
| `scan_represents` | A fresh scan, which reads sizes only, describes the folder |
| `check_duplicate_sound` | A reported duplicate is a file in the folder with the same contents |
| `check_unique_absent` | A file reported unique is not in the folder under any name (no assumption) |
| `check_cost_zero_iff` | `check` hashes nothing exactly when no file in the folder has that size (no assumption) |
| `check_unhashed` | After `check`, the file's size group is fully hashed, so no file is hashed twice in a run |
| `check_represents`, `add_represents` | `check` and `add` keep the representation exact |

### A whole run

| Theorem | Statement |
|---|---|
| `organize_truthful` | Every event names a file in the final library with the source's contents |
| `organize_complete` | Every source file's contents end up in its destination folder |
| `organize_only_appends` | Existing files are kept, unchanged and in place |
| `organize_no_new_duplicates` | Files added to a folder have contents not already there and not repeated, under names not already taken |
| `organize_names_unique` | Names never collide, so nothing is overwritten, provided they didn't collide before |
| `organize_idempotent` | Organizing the same sources into the result again copies nothing |
| `dry_run_matches_real_run` | A dry run reports exactly the events of a real run (no assumption) |
| `dry_run_writes_nothing` | A dry run leaves the disk untouched (no assumption) |
| `real_run_writes_library` | A real run's disk holds exactly the library it reports (no assumption) |

### Proof structure

- **Folder meaning.** `Group.norm` reads a size group as a digest list, hashing whatever is still unhashed. `Represents` states that these lists describe exactly the folder's files. Because `hashAll` preserves `norm`, lazy hashing can't change a group's meaning.
- **Run invariant.** `Inv` holds between steps in both modes: every folder's groups describe the library, and a name is taken exactly when the library uses it.
- **Dry-run parity.** `Sim` relates a dry-run state to a real-run state that agree on the library, the taken names, and every group's `norm`. A dry run records `Unhashed(source)` where a real run records `Hashed(digest)`, but both have the same `norm`. The two runs therefore make the same decisions, including which duplicate name gets reported.

## How the model maps to the Rust code

| Lean | Rust |
|---|---|
| `Group` (`hashed`, `unhashed`) | `SizeGroup` |
| `FolderContents` | One `ContentIndex` in `DestinationIndex::PerFolder` |
| `FolderContents.groups : Nat → Group` | `ContentIndex::by_size` (an empty group means an absent key) |
| `FolderContents.added` | The folder's paths in `ClaimedPaths` |
| `Group.hashAll` | `SizeGroup::hash_all` |
| `findName` on an appended list | `HashMap::entry(..).or_insert` (the first insertion wins) |
| `FolderContents.scan`, `check`, `add` | `ContentIndex::of_folder`, `check`, `add` |
| `RunState.taken` | `!ClaimedPaths::is_free` |
| `Env.fresh` | `candidate_names(..).find(ClaimedPaths::is_free)` |
| `step`, `stepContents` | `Organizer::try_copy_file` |
| `run`, `organize` | `Organizer::copy_tree`, `organize` |
| `RunState.lib` / `disk` | The library as the run sees it / what is actually written |

## What the model leaves out

The model checks the algorithm, not the I/O. These parts are abstracted away and are covered by the Rust tests instead:

- **Errors.** Unreadable files, sources that change mid-copy (`FileStamp`), and `Event::Failed` are not modeled; the model covers runs in which every file succeeds. In Rust, a failure leaves a folder's `norm` unchanged, because `hash_all` is all-or-nothing.
- **Capture dates.** Each source carries its folder `key` directly. `capture_date` (including CRW parsing) and time zones are not modeled.
- **Source selection.** The run's source list is whatever files the walk yields. `--only` just shortens that list, so every theorem holds for any selection.
- **Library-wide duplicates.** The default scope checks each file against one index of the whole destination instead of its own folder. That mode is not modeled; the Rust tests cover it.
- **Lazy scanning.** Folders are scanned up front. Rust scans on first use, which sees the same files because a folder is only written after it has been scanned.
- **File system details.** Hidden files, symlinks, non-UTF-8 names, timestamps, permissions, atomic staging, crashes, and concurrent runs.
- **Naming policy.** `Env.fresh` is any function that returns an untaken name. The `IMG_1.jpg` suffix scheme is one such function.
