/-!
# A model of `photo-org organize`

This file is an executable model of the Rust implementation, at the level of
the design doc: folders, size groups, lazy hashing, naming, and dry runs.
I/O errors, metadata parsing, and timestamps are abstracted away (see
`README.md` for the full list of what is and isn't modeled).

Type parameters used throughout:

* `K` — a destination folder key (`yyyy/mm`); the capture date is abstracted
  into each source file's `key`.
* `C` — file contents (the bytes).
* `N` — a file name.
* `D` — a digest (SHA-256).
-/

namespace PhotoOrg

/-- Point update of a function; models `HashMap::insert` / `get_mut`. -/
def upd {α β : Type} [DecidableEq α] (f : α → β) (a : α) (b : β) : α → β :=
  fun x => if x = a then b else f x

@[simp] theorem upd_same {α β : Type} [DecidableEq α] (f : α → β) (a : α) (b : β) :
    upd f a b a = b := by simp [upd]

@[simp] theorem upd_ne {α β : Type} [DecidableEq α] (f : α → β) {a x : α} (b : β)
    (h : x ≠ a) : upd f a b x = f x := by simp [upd, h]

/-- What the model abstracts over: file sizes, the hash function, and the
name-picking policy (`candidate_names` + `is_name_free` in Rust). -/
structure Env (C N D : Type) where
  /-- Byte length of a file with these contents (`metadata.len()`). -/
  size : C → Nat
  /-- SHA-256 of the contents (`Digest::of_file`). -/
  hash : C → D
  /-- Picks a destination name for `wanted`, given which names are taken. -/
  fresh : (taken : N → Bool) → (wanted : N) → N
  /-- The picked name is never taken (Rust: the first free candidate). -/
  fresh_free : ∀ (taken : N → Bool) (wanted : N), taken (fresh taken wanted) = false

/-- The cryptographic assumption: two files of the same size with the same
SHA-256 have the same contents. This is exactly the test the Rust code uses. -/
def Env.CollisionFree {C N D : Type} (env : Env C N D) : Prop :=
  ∀ a b, env.size a = env.size b → env.hash a = env.hash b → a = b

/-- The files of one folder, as `(name, contents)` pairs. -/
abbrev Files (C N : Type) := List (N × C)

/-- `SizeGroup`: the files of one size, hashed or not yet hashed. -/
structure Group (C N D : Type) where
  /-- `(digest, name)`; the first entry for a digest wins (`or_insert`). -/
  hashed : List (D × N)
  /-- `KnownFile`s: a name and the contents found at `contents_at`. -/
  unhashed : List (N × C)

/-- `FolderContents`: one destination folder's size groups and added names.

A size with no files maps to the empty group, standing for an absent
`HashMap` key; groups are never emptied once created. -/
structure FolderContents (C N D : Type) where
  groups : Nat → Group C N D
  added : List N

/-- The result of `FolderContents::check`. -/
inductive Check (N D : Type) where
  | duplicate (existing : N)
  | unique (digest : Option D)

/-- The argument of `FolderContents::add`. -/
inductive Contents (C D : Type) where
  | hashed (digest : D)
  | unhashed (contents : C)

/-- One file to import. `key` is its `yyyy/mm` folder, already derived from
its capture date. -/
structure Source (K C N : Type) where
  key : K
  name : N
  content : C

/-- What `organize` reports for one source file. -/
inductive Event (N : Type) where
  | copied (to : N)
  | duplicate (existing : N)
  deriving DecidableEq

variable {K C N D : Type} [DecidableEq K] [DecidableEq N] [DecidableEq D]

/-- First name recorded for digest `d`; models `HashMap<Digest, PathBuf>::get`
on a map built with `or_insert` (first insertion wins). -/
def findName (d : D) : List (D × N) → Option N
  | [] => none
  | (d', n) :: rest => if d' = d then some n else findName d rest

namespace Group

def empty : Group C N D := ⟨[], []⟩

/-- Whether the group has no files, i.e. its size is absent from `by_size`. -/
def isEmpty (g : Group C N D) : Bool := g.hashed.isEmpty && g.unhashed.isEmpty

/-- The group as a digest map, hashing whatever is still unhashed. This is the
group's meaning: the dry run and the real run agree on it at every step. -/
def norm (env : Env C N D) (g : Group C N D) : List (D × N) :=
  g.hashed ++ g.unhashed.map fun e => (env.hash e.2, e.1)

/-- `SizeGroup::hash_all`. -/
def hashAll (env : Env C N D) (g : Group C N D) : Group C N D := ⟨g.norm env, []⟩

/-- Recording one added file in its group (`FolderContents::add`). -/
def add (g : Group C N D) (n : N) : Contents C D → Group C N D
  | .hashed d => { g with hashed := g.hashed ++ [(d, n)] }
  | .unhashed c => { g with unhashed := g.unhashed ++ [(n, c)] }

end Group

namespace FolderContents

/-- `FolderContents::scan`: every file goes, unhashed, into its size group. -/
def scan (env : Env C N D) (files : Files C N) : FolderContents C N D where
  groups sz := ⟨[], files.filter fun e => env.size e.2 == sz⟩
  added := []

/-- `FolderContents::check`. Returns the result, the updated folder, and how
many files were hashed (the I/O the design wants to avoid). -/
def check (env : Env C N D) (f : FolderContents C N D) (c : C) :
    Check N D × FolderContents C N D × Nat :=
  let sz := env.size c
  let g := f.groups sz
  if g.isEmpty then (.unique none, f, 0)
  else
    let g' := g.hashAll env
    let f' := { f with groups := upd f.groups sz g' }
    let cost := g.unhashed.length + 1
    match findName (env.hash c) g'.hashed with
    | some m => (.duplicate m, f', cost)
    | none => (.unique (some (env.hash c)), f', cost)

/-- `FolderContents::add`. -/
def add (f : FolderContents C N D) (n : N) (sz : Nat) (contents : Contents C D) :
    FolderContents C N D where
  groups := upd f.groups sz ((f.groups sz).add n contents)
  added := n :: f.added

end FolderContents

/-- The state of one `organize` run.

`lib` is the library as the run sees it: what is on disk plus, in a dry run,
the copies it would have made. `disk` is what is actually on disk. -/
structure RunState (K C N D : Type) where
  lib : K → Files C N
  disk : K → Files C N
  folders : K → FolderContents C N D

namespace RunState

/-- `FolderContents::is_name_free`, negated: on disk, or added in this run. -/
def taken (st : RunState K C N D) (k : K) (n : N) : Bool :=
  (st.disk k).any (fun e => e.1 == n) || (st.folders k).added.contains n

/-- The state before any file is processed. Each folder is scanned up front;
Rust scans lazily on first use, which sees the same files because a folder is
only written after it has been scanned. -/
def initial (env : Env C N D) (lib : K → Files C N) : RunState K C N D :=
  ⟨lib, lib, fun k => FolderContents.scan env (lib k)⟩

end RunState

/-- `Organizer::try_copy_file` for one source file. -/
def step (env : Env C N D) (dryRun : Bool) (st : RunState K C N D)
    (s : Source K C N) : Event N × RunState K C N D :=
  let (result, f, _) := (st.folders s.key).check env s.content
  match result with
  | .duplicate m => (.duplicate m, { st with folders := upd st.folders s.key f })
  | .unique known =>
    -- `check` never changes `added`, so the names taken are as before it.
    let n := env.fresh (st.taken s.key) s.name
    let contents : Contents C D :=
      if dryRun then
        match known with
        | some d => .hashed d
        | none => .unhashed s.content
      else
        -- `copy_atomically` keeps the known digest; `copy_and_hash_atomically`
        -- computes it from the bytes it copies.
        .hashed (known.getD (env.hash s.content))
    let entry := (n, s.content)
    (.copied n,
      { lib := upd st.lib s.key (st.lib s.key ++ [entry])
        disk := if dryRun then st.disk else upd st.disk s.key (st.disk s.key ++ [entry])
        folders := upd st.folders s.key ((f.add n (env.size s.content) contents)) })

/-- Processes source files in order (`copy_tree`). -/
def run (env : Env C N D) (dryRun : Bool) :
    RunState K C N D → List (Source K C N) → List (Event N) × RunState K C N D
  | st, [] => ([], st)
  | st, s :: rest =>
    let (e, st') := step env dryRun st s
    let (es, st'') := run env dryRun st' rest
    (e :: es, st'')

/-- `organize`: the events it reports and the final state. -/
def organize (env : Env C N D) (dryRun : Bool) (lib : K → Files C N)
    (sources : List (Source K C N)) : List (Event N) × RunState K C N D :=
  run env dryRun (RunState.initial env lib) sources

end PhotoOrg
