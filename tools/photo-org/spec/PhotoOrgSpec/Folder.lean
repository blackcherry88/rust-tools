import PhotoOrgSpec.Model

/-!
# One folder: lazy hashing is a faithful duplicate check

`Represents env f F` says the lazily hashed `FolderContents` `f` describes
exactly the files `F`. The main results:

* `scan_represents` — a fresh scan represents the folder.
* `check_duplicate_sound` — a reported duplicate really has the same contents.
* `check_unique_absent` — a file reported unique is not in the folder.
* `check_cost_zero_iff` — nothing is hashed exactly when no file has that size.
* `check_represents`, `add_represents` — the representation is maintained.
-/

namespace PhotoOrg

-- The model's types carry decidable equality as standing assumptions; not
-- every lemma needs every instance.
set_option linter.unusedSectionVars false

variable {C N D : Type} [DecidableEq N] [DecidableEq D]
variable (env : Env C N D)

/-! ## `findName` -/

theorem findName_some {d : D} {m : N} :
    ∀ {l : List (D × N)}, findName d l = some m → (d, m) ∈ l
  | [], h => by simp [findName] at h
  | (d', n) :: rest, h => by
    unfold findName at h
    split at h
    · simp_all
    · exact List.mem_cons_of_mem _ (findName_some h)

theorem findName_none {d : D} :
    ∀ {l : List (D × N)}, findName d l = none → ∀ m, (d, m) ∉ l
  | [], _, _ => by simp
  | (d', n) :: rest, h, m => by
    unfold findName at h
    split at h
    · simp at h
    · rename_i hne
      have := findName_none h m
      simp only [List.mem_cons, Prod.mk.injEq, not_or]
      exact ⟨fun ⟨hd, _⟩ => hne hd.symm, this⟩

/-! ## What a folder's size groups mean -/

/-- The lazily hashed folder `f` describes exactly the files `F`:
every digest entry belongs to a file of that size and digest, and every file
has an entry under its own size and digest. Only `norm` matters, so hashing a
group (`hashAll`) never changes what it represents. -/
def Represents (f : FolderContents C N D) (F : Files C N) : Prop :=
  (∀ sz d m, (d, m) ∈ (f.groups sz).norm env →
      ∃ c, (m, c) ∈ F ∧ env.size c = sz ∧ env.hash c = d) ∧
  (∀ n c, (n, c) ∈ F → ∃ m, (env.hash c, m) ∈ (f.groups (env.size c)).norm env)

/-- `Contents` passed to `add` for a file with contents `c`: either its true
digest, or a place to read exactly those bytes later. -/
def Contents.Describes (contents : Contents C D) (c : C) : Prop :=
  contents = .hashed (env.hash c) ∨ contents = .unhashed c

theorem Group.isEmpty_iff (g : Group C N D) : g.isEmpty = true ↔ g.norm env = [] := by
  simp [Group.isEmpty, Group.norm]

@[simp] theorem Group.norm_hashAll (g : Group C N D) :
    (g.hashAll env).norm env = g.norm env := by
  simp [Group.hashAll, Group.norm]

/-- Adding a described file appends its digest to the group's meaning,
provided the group holds no unhashed files (true right after `check`). -/
theorem Group.norm_add {g : Group C N D} {contents : Contents C D} {c : C} (n : N)
    (hd : contents.Describes env c) (hu : g.unhashed = []) :
    (g.add n contents).norm env = g.norm env ++ [(env.hash c, n)] := by
  rcases hd with rfl | rfl <;> simp [Group.add, Group.norm, hu]

theorem scan_represents (F : Files C N) :
    Represents env (FolderContents.scan env F) F := by
  constructor
  · intro sz d m h
    simp only [FolderContents.scan, Group.norm, List.nil_append, List.mem_map,
      List.mem_filter, beq_iff_eq, Prod.mk.injEq] at h
    obtain ⟨⟨n, c⟩, ⟨hmem, hsz⟩, hd, hn⟩ := h
    exact ⟨c, by simp_all⟩
  · intro n c h
    exact ⟨n, by simp [FolderContents.scan, Group.norm]; exact ⟨n, c, ⟨h, rfl⟩, rfl, rfl⟩⟩

/-! ## `check` -/

/-- The decision `check` makes, as a function of the group's meaning alone. -/
def decideCheck (l : List (D × N)) (d : D) : Check N D :=
  if l.isEmpty then .unique none
  else match findName d l with
    | some m => .duplicate m
    | none => .unique (some d)

section check
variable (f : FolderContents C N D) (c : C)

theorem check_result :
    (f.check env c).1 = decideCheck ((f.groups (env.size c)).norm env) (env.hash c) := by
  have hiff := Group.isEmpty_iff env (f.groups (env.size c))
  dsimp only [FolderContents.check, decideCheck]
  by_cases h : (f.groups (env.size c)).isEmpty = true
  · simp_all
  · have hne : ((f.groups (env.size c)).norm env).isEmpty = false := by
      cases hl : (f.groups (env.size c)).norm env <;> simp_all
    simp only [h, hne, Bool.false_eq_true, ↓reduceIte, Group.hashAll]
    split <;> simp_all

@[simp] theorem check_added : (f.check env c).2.1.added = f.added := by
  dsimp only [FolderContents.check]; split <;> (try split) <;> rfl

@[simp] theorem check_norm (sz : Nat) :
    ((f.check env c).2.1.groups sz).norm env = (f.groups sz).norm env := by
  dsimp only [FolderContents.check]
  split
  · rfl
  · by_cases h : sz = env.size c <;> split <;> simp [upd, h]

/-- After `check`, the file's size group is fully hashed: no file is ever
hashed twice in a run. -/
theorem check_unhashed :
    ((f.check env c).2.1.groups (env.size c)).unhashed = [] := by
  dsimp only [FolderContents.check]
  split
  · simp_all [Group.isEmpty]
  · split <;> simp [Group.hashAll]

/-- How many files `check` hashes: none if no file shares the size; otherwise
the group's not-yet-hashed files plus the incoming one. -/
theorem check_cost :
    (f.check env c).2.2 =
      if (f.groups (env.size c)).isEmpty then 0
      else (f.groups (env.size c)).unhashed.length + 1 := by
  dsimp only [FolderContents.check]
  split
  · rfl
  · split <;> simp_all

theorem check_represents {F : Files C N} (hr : Represents env f F) :
    Represents env (f.check env c).2.1 F := by
  simpa [Represents] using hr

theorem check_unique_digest {d : D} (h : (f.check env c).1 = .unique (some d)) :
    d = env.hash c := by
  rw [check_result] at h
  unfold decideCheck at h
  split at h
  · simp at h
  · split at h <;> simp_all

variable {f c}

/-- A reported duplicate is a file in the folder with the same contents. -/
theorem check_duplicate_sound (hcf : env.CollisionFree) {F : Files C N}
    (hr : Represents env f F) {m : N} (h : (f.check env c).1 = .duplicate m) :
    (m, c) ∈ F := by
  rw [check_result] at h
  unfold decideCheck at h
  split at h
  · simp at h
  · split at h
    · rename_i hfind
      cases h
      obtain ⟨c', hmem, hsz, hhash⟩ := hr.1 _ _ _ (findName_some hfind)
      rwa [hcf c' c hsz hhash] at hmem
    · simp at h

/-- A file reported unique is not in the folder under any name. -/
theorem check_unique_absent {F : Files C N} (hr : Represents env f F) {k : Option D}
    (h : (f.check env c).1 = .unique k) : ∀ n, (n, c) ∉ F := by
  intro n hmem
  obtain ⟨m, hm⟩ := hr.2 n c hmem
  rw [check_result] at h
  unfold decideCheck at h
  split at h
  · rename_i hempty
    simp_all
  · split at h
    · simp at h
    · rename_i hfind
      exact findName_none hfind m hm

/-- `check` reads no file at all exactly when no file in the folder has the
incoming file's size. -/
theorem check_cost_zero_iff {F : Files C N} (hr : Represents env f F) :
    (f.check env c).2.2 = 0 ↔ ∀ e ∈ F, env.size e.2 ≠ env.size c := by
  rw [check_cost]
  constructor
  · intro h e he hsz
    obtain ⟨m, hm⟩ := hr.2 e.1 e.2 he
    rw [hsz] at hm
    by_cases hempty : (f.groups (env.size c)).isEmpty = true
    · rw [Group.isEmpty_iff] at hempty
      rw [hempty] at hm
      simp at hm
    · simp [hempty] at h
  · intro h
    have : (f.groups (env.size c)).isEmpty = true := by
      rw [Group.isEmpty_iff]
      cases hl : (f.groups (env.size c)).norm env with
      | nil => rfl
      | cons p rest =>
        obtain ⟨d, m⟩ := p
        obtain ⟨c', hmem, hsz, _⟩ := hr.1 _ d m (by rw [hl]; simp)
        exact absurd hsz (h _ hmem)
    simp [this]

end check

/-! ## `add` -/

theorem add_represents {f : FolderContents C N D} {F : Files C N} {c : C} {n : N}
    {contents : Contents C D} (hr : Represents env f F)
    (hu : (f.groups (env.size c)).unhashed = []) (hd : contents.Describes env c) :
    Represents env (f.add n (env.size c) contents) (F ++ [(n, c)]) := by
  have hnorm := Group.norm_add env n hd hu
  constructor
  · intro sz d m h
    simp only [FolderContents.add, upd] at h
    split at h
    · subst sz
      rw [hnorm, List.mem_append] at h
      rcases h with h | h
      · obtain ⟨c', hmem, hsz, hhash⟩ := hr.1 _ _ _ h
        exact ⟨c', List.mem_append_left _ hmem, hsz, hhash⟩
      · simp only [List.mem_singleton, Prod.mk.injEq] at h
        exact ⟨c, by simp [h.2], rfl, h.1.symm⟩
    · obtain ⟨c', hmem, hsz, hhash⟩ := hr.1 _ _ _ h
      exact ⟨c', List.mem_append_left _ hmem, hsz, hhash⟩
  · intro n' c' h
    simp only [FolderContents.add, upd]
    rw [List.mem_append, List.mem_singleton] at h
    rcases h with h | h
    · obtain ⟨m, hm⟩ := hr.2 _ _ h
      refine ⟨m, ?_⟩
      split
      · rename_i hsz
        rw [hnorm]
        rw [hsz] at hm
        exact List.mem_append_left _ hm
      · exact hm
    · simp only [Prod.mk.injEq] at h
      obtain ⟨rfl, rfl⟩ := h
      exact ⟨n', by simp [hnorm]⟩

end PhotoOrg
