import PhotoOrgSpec.Folder

/-!
# A whole run: the high-level guarantees of `organize`

For `organize env dryRun lib sources`, with `lib` the library before the run:

* `organize_truthful` — every event names a file in the final library whose
  contents equal the source's (copied there, or already there).
* `organize_complete` — every source's contents end up in its folder.
* `organize_only_appends` — existing files are kept, in place, unchanged.
* `organize_no_new_duplicates` — the files added to a folder have contents
  not already there and not repeated among themselves, under fresh names.
* `organize_names_unique` — so names never collide, given they didn't before.
* `organize_idempotent` — re-running over the result copies nothing.
* `dry_run_matches_real_run` — a dry run reports exactly what a real run does,
  and `dry_run_writes_nothing` — while leaving the disk untouched;
  `real_run_writes_library` — a real run's disk is the reported library.
-/

namespace PhotoOrg

set_option linter.unusedSectionVars false

variable {K C N D : Type} [DecidableEq K] [DecidableEq C] [DecidableEq N] [DecidableEq D]
variable (env : Env C N D)

/-- The file an event refers to: the copy, or the existing duplicate. -/
def Event.name : Event N → N
  | .copied n => n
  | .duplicate m => m

/-! ## Unfolding one step -/

section step
variable {dryRun : Bool} {st : RunState K C N D} {s : Source K C N}

theorem step_of_duplicate {m : N}
    (h : ((st.folders s.key).check env s.content).1 = .duplicate m) :
    step env dryRun st s =
      (.duplicate m,
        { st with folders := upd st.folders s.key ((st.folders s.key).check env s.content).2.1 }) := by
  unfold step
  generalize ((st.folders s.key).check env s.content) = x at h ⊢
  obtain ⟨r, f, cost⟩ := x
  subst h
  rfl

/-- The `Contents` a step records for a unique file. -/
def stepContents (dryRun : Bool) (known : Option D) (c : C) : Contents C D :=
  if dryRun then
    match known with
    | some d => .hashed d
    | none => .unhashed c
  else .hashed (known.getD (env.hash c))

theorem step_of_unique {known : Option D}
    (h : ((st.folders s.key).check env s.content).1 = .unique known) :
    let n := env.fresh (st.taken s.key) s.name
    let f := ((st.folders s.key).check env s.content).2.1
    step env dryRun st s =
      (.copied n,
        { lib := upd st.lib s.key (st.lib s.key ++ [(n, s.content)])
          disk := if dryRun then st.disk else upd st.disk s.key (st.disk s.key ++ [(n, s.content)])
          folders := upd st.folders s.key
            (f.add n (env.size s.content) (stepContents env dryRun known s.content)) }) := by
  unfold step
  generalize ((st.folders s.key).check env s.content) = x at h ⊢
  obtain ⟨r, f, cost⟩ := x
  subst h
  rfl

theorem stepContents_describes (h : ((st.folders s.key).check env s.content).1 = .unique known) :
    (stepContents env dryRun known s.content).Describes env s.content := by
  cases known with
  | none => cases dryRun <;> simp [stepContents, Contents.Describes]
  | some d =>
    rw [check_unique_digest env _ _ h]
    cases dryRun <;> simp [stepContents, Contents.Describes]

end step

/-! ## The run invariant -/

/-- What holds between steps, in either mode: every folder's size groups
describe the library, and a name is taken exactly when the library uses it. -/
structure Inv (st : RunState K C N D) : Prop where
  represents : ∀ k, Represents env (st.folders k) (st.lib k)
  taken : ∀ k n, st.taken k n = true ↔ n ∈ (st.lib k).map Prod.fst

theorem initial_inv (lib : K → Files C N) : Inv env (RunState.initial env lib) where
  represents k := scan_represents env (lib k)
  taken k n := by
    simp [RunState.taken, RunState.initial, FolderContents.scan, List.any_eq_true, List.mem_map]

/-- `new` was appended to `old` with contents not in `old` and not repeated,
under names not in `old` and not repeated. -/
def FreshAppend (old new : Files C N) : Prop :=
  (new.map Prod.snd).Nodup ∧ (∀ e ∈ new, e.2 ∉ old.map Prod.snd) ∧
  (new.map Prod.fst).Nodup ∧ (∀ e ∈ new, e.1 ∉ old.map Prod.fst)

/-- A library grew from `lib` to `lib'` only by fresh appends. -/
def Grows (lib lib' : K → Files C N) : Prop :=
  ∀ k, ∃ new, lib' k = lib k ++ new ∧ FreshAppend (lib k) new

theorem Grows.refl (lib : K → Files C N) : Grows lib lib :=
  fun k => ⟨[], by simp, by simp [FreshAppend]⟩

theorem Grows.trans {a b c : K → Files C N} (hab : Grows a b) (hbc : Grows b c) : Grows a c := by
  intro k
  obtain ⟨n1, h1, f1⟩ := hab k
  obtain ⟨n2, h2, f2⟩ := hbc k
  refine ⟨n1 ++ n2, by rw [h2, h1, List.append_assoc], ?_⟩
  rw [h1] at f2
  obtain ⟨c1, d1, m1, e1⟩ := f1
  obtain ⟨c2, d2, m2, e2⟩ := f2
  simp only [List.map_append, List.mem_append] at d2 e2
  refine ⟨?_, ?_, ?_, ?_⟩
  · rw [List.map_append, List.nodup_append]
    refine ⟨c1, c2, ?_⟩
    intro a ha b hb hab
    obtain ⟨e, he, rfl⟩ := List.mem_map.1 hb
    exact d2 e he (Or.inr (hab ▸ ha))
  · intro e he
    rcases List.mem_append.1 he with he | he
    · exact d1 e he
    · exact fun h => d2 e he (Or.inl h)
  · rw [List.map_append, List.nodup_append]
    refine ⟨m1, m2, ?_⟩
    intro a ha b hb hab
    obtain ⟨e, he, rfl⟩ := List.mem_map.1 hb
    exact e2 e he (Or.inr (hab ▸ ha))
  · intro e he
    rcases List.mem_append.1 he with he | he
    · exact e1 e he
    · exact fun h => e2 e he (Or.inl h)

/-- One step keeps the invariant, grows the library only by a fresh append,
and reports a file of the final library with the source's contents. -/
theorem step_spec (hcf : env.CollisionFree) {st : RunState K C N D} (hi : Inv env st)
    (dryRun : Bool) (s : Source K C N) :
    Inv env (step env dryRun st s).2 ∧ Grows st.lib (step env dryRun st s).2.lib ∧
      ((step env dryRun st s).1.name, s.content) ∈ (step env dryRun st s).2.lib s.key := by
  have hrep := hi.represents s.key
  cases hck : ((st.folders s.key).check env s.content).1 with
  | duplicate m =>
    rw [step_of_duplicate env hck]
    refine ⟨⟨fun k => ?_, fun k n => ?_⟩, Grows.refl _, ?_⟩
    · by_cases hk : k = s.key
      · subst hk; simpa using check_represents env _ _ hrep
      · simpa [hk] using hi.represents k
    · have ht := hi.taken k n
      by_cases hk : k = s.key
      · subst hk; simpa [RunState.taken] using ht
      · simpa [RunState.taken, hk] using ht
    · exact check_duplicate_sound env hcf hrep hck
  | unique known =>
    rw [step_of_unique env hck]
    have hfree := env.fresh_free (st.taken s.key) s.name
    generalize env.fresh (st.taken s.key) s.name = n at hfree ⊢
    have hn : n ∉ (st.lib s.key).map Prod.fst := fun h => by
      simp [(hi.taken s.key n).2 h] at hfree
    have hc : s.content ∉ (st.lib s.key).map Prod.snd := fun h => by
      obtain ⟨e, he, heq⟩ := List.mem_map.1 h
      exact check_unique_absent env hrep hck e.1 (by rw [← heq]; simpa using he)
    refine ⟨⟨fun k => ?_, fun k n' => ?_⟩, fun k => ?_, by simp [Event.name]⟩
    · by_cases hk : k = s.key
      · subst hk
        simpa using add_represents env (check_represents env _ _ hrep)
          (check_unhashed env _ _) (stepContents_describes env hck)
      · simpa [hk] using hi.represents k
    · have ht := hi.taken k n'
      by_cases hk : k = s.key
      · subst hk
        cases dryRun <;> simp [RunState.taken, FolderContents.add] at ht ⊢ <;> grind
      · cases dryRun <;> simpa [RunState.taken, hk] using ht
    · by_cases hk : k = s.key
      · subst hk
        exact ⟨[(n, s.content)], by simp, by simp, by simpa using hc, by simp, by simpa using hn⟩
      · exact ⟨[], by simp [hk], by simp [FreshAppend]⟩

/-! ## Whole runs -/

/-- Every event names a file of `lib` with its source's contents. -/
def Truthful (lib : K → Files C N) : List (Source K C N) → List (Event N) → Prop
  | [], [] => True
  | s :: ss, e :: es => (e.name, s.content) ∈ lib s.key ∧ Truthful lib ss es
  | _, _ => False

theorem Truthful.mono {lib lib' : K → Files C N} (hg : Grows lib lib') :
    ∀ {ss : List (Source K C N)} {es : List (Event N)}, Truthful lib ss es → Truthful lib' ss es
  | [], [], _ => trivial
  | s :: _, _ :: _, ⟨hm, ht⟩ => by
    obtain ⟨new, h, _⟩ := hg s.key
    exact ⟨by rw [h]; exact List.mem_append_left _ hm, Truthful.mono hg ht⟩
  | [], _ :: _, h => h.elim
  | _ :: _, [], h => h.elim

theorem Truthful.complete {lib : K → Files C N} :
    ∀ {ss : List (Source K C N)} {es : List (Event N)}, Truthful lib ss es →
      ∀ s ∈ ss, ∃ n, (n, s.content) ∈ lib s.key
  | [], [], _, _, h => by simp at h
  | s :: _, e :: _, ⟨hm, ht⟩, s', h => by
    rcases List.mem_cons.1 h with rfl | h
    · exact ⟨_, hm⟩
    · exact Truthful.complete ht s' h
  | [], _ :: _, h, _, _ => h.elim
  | _ :: _, [], h, _, _ => h.elim

theorem run_spec (hcf : env.CollisionFree) (dryRun : Bool) :
    ∀ (sources : List (Source K C N)) {st : RunState K C N D}, Inv env st →
      Inv env (run env dryRun st sources).2 ∧ Grows st.lib (run env dryRun st sources).2.lib ∧
        Truthful (run env dryRun st sources).2.lib sources (run env dryRun st sources).1
  | [], _, hi => ⟨hi, Grows.refl _, trivial⟩
  | s :: rest, st, hi => by
    obtain ⟨hi', hg, hm⟩ := step_spec env hcf hi dryRun s
    obtain ⟨hi'', hg', ht⟩ := run_spec hcf dryRun rest hi'
    refine ⟨hi'', hg.trans hg', ?_, ht⟩
    obtain ⟨new, h, _⟩ := hg' s.key
    simp only [run]
    rw [h]
    exact List.mem_append_left _ hm

section organize
variable (hcf : env.CollisionFree) (dryRun : Bool) (lib : K → Files C N)
  (sources : List (Source K C N))
include hcf

/-- Every event names a file in the final library with the source's contents. -/
theorem organize_truthful :
    Truthful (organize env dryRun lib sources).2.lib sources (organize env dryRun lib sources).1 :=
  (run_spec env hcf dryRun sources (initial_inv env lib)).2.2

/-- The library only grows, by appending files with new contents under new names. -/
theorem organize_grows : Grows lib (organize env dryRun lib sources).2.lib :=
  (run_spec env hcf dryRun sources (initial_inv env lib)).2.1

/-- After a run, every source file's contents are in its destination folder. -/
theorem organize_complete :
    ∀ s ∈ sources, ∃ n, (n, s.content) ∈ (organize env dryRun lib sources).2.lib s.key :=
  (organize_truthful env hcf dryRun lib sources).complete

/-- Files already in the library are kept, unchanged and in place. -/
theorem organize_only_appends (k : K) : lib k <+: (organize env dryRun lib sources).2.lib k := by
  obtain ⟨new, h, _⟩ := organize_grows env hcf dryRun lib sources k
  rw [h]
  exact List.prefix_append _ _

/-- A run never creates a duplicate: what it adds to a folder has contents
that were not there and are not repeated, under names that were not taken. -/
theorem organize_no_new_duplicates (k : K) :
    ∃ new, (organize env dryRun lib sources).2.lib k = lib k ++ new ∧ FreshAppend (lib k) new :=
  organize_grows env hcf dryRun lib sources k

/-- A run never reuses a name, so it never overwrites a file. -/
theorem organize_names_unique (k : K) (h : ((lib k).map Prod.fst).Nodup) :
    (((organize env dryRun lib sources).2.lib k).map Prod.fst).Nodup := by
  obtain ⟨new, hlib, -, -, hnodup, hfresh⟩ := organize_grows env hcf dryRun lib sources k
  rw [hlib, List.map_append, List.nodup_append]
  refine ⟨h, hnodup, ?_⟩
  intro a ha b hb hab
  obtain ⟨e, he, rfl⟩ := List.mem_map.1 hb
  exact hfresh e he (hab ▸ ha)

end organize

/-! ## Idempotence -/

/-- If every source's contents are already in its folder, a run only reports
duplicates. -/
theorem run_all_present (hcf : env.CollisionFree) (dryRun : Bool) :
    ∀ (sources : List (Source K C N)) {st : RunState K C N D}, Inv env st →
      (∀ s ∈ sources, ∃ n, (n, s.content) ∈ st.lib s.key) →
      ∀ e ∈ (run env dryRun st sources).1, ∃ m, e = .duplicate m
  | [], _, _, _ => by simp [run]
  | s :: rest, st, hi, hall => by
    obtain ⟨hi', hg, -⟩ := step_spec env hcf hi dryRun s
    have hall' : ∀ s' ∈ rest, ∃ n, (n, s'.content) ∈ (step env dryRun st s).2.lib s'.key := by
      intro s' hs'
      obtain ⟨n, hn⟩ := hall s' (List.mem_cons_of_mem _ hs')
      obtain ⟨new, h, _⟩ := hg s'.key
      exact ⟨n, by rw [h]; exact List.mem_append_left _ hn⟩
    intro e he
    simp only [run, List.mem_cons] at he
    rcases he with rfl | he
    · obtain ⟨n, hn⟩ := hall s List.mem_cons_self
      cases hck : ((st.folders s.key).check env s.content).1 with
      | duplicate m => exact ⟨m, by rw [step_of_duplicate env hck]⟩
      | unique known =>
        exact absurd hn (check_unique_absent env (hi.represents s.key) hck n)
    · exact run_all_present hcf dryRun rest hi' hall' e he

/-- Organizing the same sources into the resulting library again copies nothing. -/
theorem organize_idempotent (hcf : env.CollisionFree) (dryRun : Bool) (lib : K → Files C N)
    (sources : List (Source K C N)) :
    ∀ e ∈ (organize env dryRun (organize env false lib sources).2.lib sources).1,
      ∃ m, e = .duplicate m :=
  run_all_present env hcf dryRun sources (initial_inv env _)
    (organize_complete env hcf false lib sources)

/-! ## Dry runs -/

/-- A dry-run state and a real-run state that agree on everything observable:
the library, the names taken, and every size group's meaning. -/
def Sim (a b : RunState K C N D) : Prop :=
  a.lib = b.lib ∧ (∀ k n, a.taken k n = b.taken k n) ∧
    ∀ k sz, ((a.folders k).groups sz).norm env = ((b.folders k).groups sz).norm env

theorem check_congr {f g : FolderContents C N D} {c : C}
    (h : ∀ sz, (f.groups sz).norm env = (g.groups sz).norm env) :
    (f.check env c).1 = (g.check env c).1 := by
  rw [check_result, check_result, h]

theorem step_sim {a b : RunState K C N D} (h : Sim env a b) (s : Source K C N) :
    (step env true a s).1 = (step env false b s).1 ∧
      Sim env (step env true a s).2 (step env false b s).2 := by
  obtain ⟨hlib, htaken, hnorm⟩ := h
  have hcheck := check_congr env (c := s.content) (hnorm s.key)
  cases hck : ((a.folders s.key).check env s.content).1 with
  | duplicate m =>
    rw [hck] at hcheck
    rw [step_of_duplicate env hck, step_of_duplicate env hcheck.symm]
    refine ⟨rfl, hlib, fun k n => ?_, fun k sz => ?_⟩
    · have ht := htaken k n
      by_cases hk : k = s.key
      · subst hk; simpa [RunState.taken] using ht
      · simpa [RunState.taken, hk] using ht
    · by_cases hk : k = s.key
      · subst hk; simpa using hnorm s.key sz
      · simpa [hk] using hnorm k sz
  | unique known =>
    rw [hck] at hcheck
    rw [step_of_unique env hck, step_of_unique env hcheck.symm]
    have hfresh : env.fresh (a.taken s.key) s.name = env.fresh (b.taken s.key) s.name := by
      rw [show a.taken s.key = b.taken s.key from funext (htaken s.key)]
    rw [← hfresh]
    generalize env.fresh (a.taken s.key) s.name = n
    refine ⟨rfl, by rw [hlib], fun k n' => ?_, fun k sz => ?_⟩
    · have ht := htaken k n'
      by_cases hk : k = s.key
      · subst hk
        simp [RunState.taken, FolderContents.add] at ht ⊢
        grind
      · simpa [RunState.taken, hk] using ht
    · by_cases hk : k = s.key
      · subst hk
        by_cases hsz : sz = env.size s.content
        · subst hsz
          simp only [FolderContents.add, upd_same]
          rw [Group.norm_add env n (stepContents_describes env hck) (check_unhashed env _ _),
            Group.norm_add env n (stepContents_describes env hcheck.symm) (check_unhashed env _ _),
            check_norm, check_norm, hnorm]
        · simpa [FolderContents.add, hsz] using hnorm s.key sz
      · simpa [hk] using hnorm k sz

theorem run_sim :
    ∀ (sources : List (Source K C N)) {a b : RunState K C N D}, Sim env a b →
      (run env true a sources).1 = (run env false b sources).1 ∧
        Sim env (run env true a sources).2 (run env false b sources).2
  | [], _, _, h => ⟨rfl, h⟩
  | s :: rest, a, b, h => by
    obtain ⟨he, h'⟩ := step_sim env h s
    obtain ⟨hes, h''⟩ := run_sim rest h'
    simp only [run]
    exact ⟨by rw [he, hes], h''⟩

/-- A dry run reports exactly the events of a real run and ends with the
same library view. No assumption about hashing is needed. -/
theorem dry_run_matches_real_run (lib : K → Files C N) (sources : List (Source K C N)) :
    (organize env true lib sources).1 = (organize env false lib sources).1 ∧
      (organize env true lib sources).2.lib = (organize env false lib sources).2.lib :=
  let h := run_sim env sources (a := RunState.initial env lib) (b := RunState.initial env lib)
    ⟨rfl, fun _ _ => rfl, fun _ _ => rfl⟩
  ⟨h.1, h.2.1⟩

theorem run_disk_dry : ∀ (sources : List (Source K C N)) (st : RunState K C N D),
    (run env true st sources).2.disk = st.disk
  | [], _ => rfl
  | s :: rest, st => by
    simp only [run]
    rw [run_disk_dry rest]
    cases hck : ((st.folders s.key).check env s.content).1 with
    | duplicate m => rw [step_of_duplicate env hck]
    | unique known => rw [step_of_unique env hck]; rfl

/-- A dry run leaves the disk exactly as it was. -/
theorem dry_run_writes_nothing (lib : K → Files C N) (sources : List (Source K C N)) :
    (organize env true lib sources).2.disk = lib :=
  run_disk_dry env sources _

theorem run_disk_real : ∀ (sources : List (Source K C N)) (st : RunState K C N D),
    st.disk = st.lib → (run env false st sources).2.disk = (run env false st sources).2.lib
  | [], _, h => h
  | s :: rest, st, h => by
    simp only [run]
    apply run_disk_real rest
    cases hck : ((st.folders s.key).check env s.content).1 with
    | duplicate m => rw [step_of_duplicate env hck]; exact h
    | unique known => rw [step_of_unique env hck]; simp [h]

/-- A real run leaves the disk holding exactly the library it reports. -/
theorem real_run_writes_library (lib : K → Files C N) (sources : List (Source K C N)) :
    (organize env false lib sources).2.disk = (organize env false lib sources).2.lib :=
  run_disk_real env sources _ rfl

end PhotoOrg
