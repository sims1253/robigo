# G4 R3: C stream follow-ups (from #1239's review)

Track R3, batch 2. #1239's review threads, each with what happens to it.

## Work items

- **A. The writer keeps a native stream's whole pass** (`serialize/write.rs`,
  `deliver`). `deliver` hands each chunk to `OutBytes`/`OutChar` but leaves
  it in `out.buf`, so `R_Serialize` through a C stream holds the payload
  twice: once in our buffer, once in the sink's. GNU R keeps nothing. This
  is nanonext's and mirai's large-object path. Plan: drop the delivered
  prefix, and count the bytes delivered so far as an absolute offset, so
  the `WErr::Restart` skip still lines up with the chunks it rewrites.
  Proof: a peak-RSS row for `R_Serialize` of a ~1 GB numeric vector
  through a counting `OutBytes` stream, robigo before and after, against
  GNU R 4.6.2. If draining fights the restart design, this line records
  why before anything else is built.
- **B. A guessed-hashed environment refuses an unhashed one**
  (`serialize/read.rs`, `env`). The enclosure look-ahead marks the
  environment "guessed" when it meets a hooked object anywhere in the
  enclosure's subtree, not only in the enclosure item itself. A truly
  unhashed environment then gets the error about a hook, which names the
  wrong cause. R6 makes its environments with `hash = FALSE`, and an R6
  object whose enclosure chain reaches an external pointer a
  `serial_config` hook takes (torch, arrow) is mirai's case, so this is
  not a corner.
  - Deciding the kind after the four items are read is ruled out by the
    environment's layout. A hashed environment is a node with a HASHTAB.
    An unhashed one is a slot frame: a different allocation with its own
    fields (`Cx::new_env`, `env::kind`, which asserts that a node has a
    table). The shell is registered for references before its contents
    are read, and those contents can point back at it, so the object
    cannot be swapped for one of the other kind after the HASHTAB is
    read.
  - Not pursued: converting the object in place (a slot frame is larger
    than a node), and re-pointing the references already read (a walk
    over objects the hooks returned).
  - Also not exact: reading the enclosure in full before making the
    shell (reserve its reference slot, then FRAME's first integer
    decides the kind). It fails on the common shape: the enclosure
    usually refers back to the child (the outer frame holds `h <- g()`,
    and h's environment is g's frame), and that reference arrives before
    the enclosure has been read to its end.
  - Fallback (the review's suggestion; accepted): keep the guess, and
    when a guessed shell reads a nil HASHTAB, restore FRAME's bindings
    into the hashed shell instead of raising the error. What still
    differs from GNU R is the kind: the environment is hashed where GNU
    R's is unhashed. Serializing it again writes a HASHTAB where GNU R
    writes FRAME, and `ls(sorted = FALSE)` may list in another order
    when there is more than one binding. A case records both engines'
    output.
  - Tests, through a C stream with hooks:
    - The shape that takes the guess: a function frame below a frame
      that holds a hooked pointer, as in
      `f <- function() { p <- <hooked extptr>; g <- function() { x <- 1; function() x }; h <- g(); h }`.
      h's environment is g's frame (unhashed); its enclosure is f's
      frame, which holds p and refers back through h. Round-trip f()'s
      result, check that x and p are reachable and that the closure
      runs.
    - The control, an R6-shaped object: its environments have
      `emptyenv()` or a namespace as enclosure, and the hooked pointer
      sits in FRAME, which the look-ahead does not skip (it reads only
      FRAME's first flag). It must not take the guessed path: it stays
      unhashed, and serializing it again gives GNU R's recorded bytes.
- **C. `HOOKED_PERSIST` matched as a string** (`serialize/read.rs`,
  `peek_env_hashed`). B keeps the look-ahead, so this becomes a typed
  skip error.
- **D. Native vector payloads read whole** (`serialize/read.rs`,
  Binary/XDR and ascii vectors). The payload is buffered in full before
  `alloc_vector_raw`. Plan: read in bounded chunks into the rooted
  vector, if A's change makes that natural. Otherwise this line records
  why not (each read runs C code, which may collect).

Small items, in batch 2's first commit:

- **E.** `native_ascii_elements` takes the element width and allocates
  `len * width` up front.
- **F.** `OutStream::byte` records its chunk on chunked formats, so
  `deliver`'s invariant (one chunk entry per write) holds by
  construction. The chunk lengths drive a C callback, so a debug_assert
  alone is not enough.
- **G.** `COut::write` without the per-write `Vec`: one `OutBytes` call
  when the piece fits a `c_int`, chunked only beyond. It runs on every
  `OutBytes` in every format. Proof: before/after instruction counts for
  serializing a list of many small objects.
- **H.** `R_InitOutPStream` stores `out_char`/`out_bytes` with the types
  it receives, as `RInPStreamSt` does, so both transmutes go.
- **I.** `get_attributes`'s doc says that the caller does the
  environment C-stack check (`R_getAttributes` does it; `attributes()`
  matches GNU R, which has none).

## Done so far

- Round 3 (test support, `serialize_pstream.c`): hook data and the
  restore hook's tag PROTECTed; `realloc`/`malloc` checked; INT_MAX
  guards; named PERSISTSXP constants; the buffer freed through
  `R_ExecWithCleanup` on every exit. `in_check` was already `void`.
  GNU R 4.6.2 re-recorded the four pstream cases byte-identical
  (`corpus.py record --all` on `robigo-oracle:4.6.2`). robigo passes
  the same 3 of 4 plainly, under `ROBIGO_GCTORTURE=1`, and under
  gctorture with `ROBIGO_GC_MOVE=1`.
- E, F: done. Neither changes output, so no test can fail first; the
  pstream cases cover both paths.
- G: done. Callgrind, `R_Serialize` inclusive, 9 serializations (xdr,
  binary, ascii) of a 25,000-element list of small objects through a C
  stream: 657,191,475 to 576,524,890 instructions (-12.3%).
- H: done. The callbacks are stored with the types `R_InitOutPStream`
  receives (the stream argument as an address, as `RInPStreamSt`'s are).
  Typing them with the struct instead would expose a private type
  through the export table.
- I and the `CAR(env)` contract: comments.

- A: done. The writer gives a C stream its bytes once there are 64 KB
  of them, between GNU R's blocks of a vector and between a list's
  elements, and drops them; the absolute counts make a restarted walk
  drop its writes up to them. Draining fit the restart design as it was;
  nothing clever was needed. A raw vector is now written in GNU R's
  8096-byte `OutBytes` calls.

  | `R_Serialize`, 1 GB numeric vector, counting `OutBytes` | VmHWM growth |
  |---|---|
  | GNU R 4.6.2 | 3 MB |
  | robigo before | 954 MB |
  | robigo after | 0 MB |

  Case `serialize_pstream_large`: GNU R's `OutBytes` counts (41 before,
  where GNU R makes 43).
- D: done, as GNU R reads: the vector is made first and rooted, then
  filled by 8096-element blocks, one `InBytes` call each in the binary
  formats. `serialize_pstream_large` prints the `InBytes` counts: 25
  before, where GNU R makes 43.
- B, C: done (the fallback). The guessed hashed shell takes FRAME's
  binding cells into its table; the look-ahead's stop is
  `SkipErr::Hooked`. `serialize_pstream_env_guess` (f/g/h, and the
  R6-shaped control that stays unhashed and serializes again as GNU R's)
  passes; `serialize_pstream_enclos_unhashed` passes;
  `serialize_pstream_env_guess_kind` records the kind's divergence (no
  marker): `ls(sorted = FALSE)` gives w x y z where GNU R gives w z y x,
  and the environment serializes again in 744 bytes (HASHTAB) where GNU
  R's takes 624 (FRAME). The refusal's baseline line is gone.

Round 4 declines (GNU R 4.6.2 source lines in the thread replies):
OutChar-only ascii streams (serialize.c:569), InChar NULL (383, 389,
495), version 0 (1430, 1451), asciihex kind 4 (586, 611-612),
`SETCDR(env, non-env)`, `R_tryEvalSilent`'s restore on unwind.

#1239's round 5 (22 threads on its merged head) repeated rounds 3 and 4.
The 17 the replies point at commits of this branch: A, C, E, F, G, H
and the eight test-support items. The rest were declined with GNU R
4.6.2 source lines.

Sol review of this branch (GPT-6.2 Sol, high; 3 rounds, approved):

- Fixed: the environment look-ahead skipped a vector in its enclosure
  with one `InBytes` call. It now reads by GNU R's blocks too.
  `serialize_pstream_large` gained the enclosure case: GNU R makes 105
  `InBytes` calls; robigo made 93 before the fix.
- Fixed: `put_blocks` borrows each block only while it encodes it, and
  the ascii raw path does the same.
- Fixed: a walk that started over must match what the stream already
  has, in chunks and bytes, and must reach it. Otherwise it raises an R
  error instead of slicing out of range or ending with a partial stream.
- Fixed: `restore_frame_hashed` collects the binding cells once.
- Declined:
  - A decode into `alloc_vector_raw`'s storage: this is main's
    non-stream path's pattern, and the heap's bytes are initialized.
  - A pairlist tail's flush: a rare shape in a hot loop.
  - The test helper's buffer before cleanup: no case reaches the
    coercion errors.
