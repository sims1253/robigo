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
  - Fallback (the review's suggestion): keep the guess, and when a
    guessed shell reads a nil HASHTAB, restore FRAME's bindings into the
    hashed shell instead of raising the error. What still differs from
    GNU R is the kind: the environment is hashed where GNU R's is
    unhashed. Serializing it again writes a HASHTAB where GNU R writes
    FRAME, and `ls(sorted = FALSE)` may list in another order. A case
    shows both engines' output.
  - Test either way: an R6-shaped round trip (an unhashed environment
    whose enclosure holds a hooked external pointer) through a C stream
    with hooks.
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
