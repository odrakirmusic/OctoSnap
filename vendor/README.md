# vendor/

Other people's code that OctoSnap builds with a change of its own. Everything else comes from crates.io, as they published it.

## rten

[rten](https://github.com/robertknight/rten) 0.28.0 by Robert Knight, under the MIT licence or the Apache licence 2.0, whichever you prefer (`rten/LICENSE-MIT.txt`, `rten/LICENSE-APACHE.txt`). It runs the models that read text in a capture (`crates/ocr`).

It is the crate exactly as crates.io has it, except for three things. Each is marked "OctoSnap's" in the code.

**One loop is written so that the compiler can vectorise it.** It is in `rten/src/ops/conv/depthwise.rs` and multiplies a row of a picture by one weight. As published, it reads its input a variable number of pixels apart, so the compiler cannot turn it into vector instructions, even though the models nearly always read every pixel. The change is a plain loop for that case, in front of the other one. It does the same arithmetic in the same order, so the results are the same to the last bit, and a page of 22 lines is read in about three quarters of the time.

**Two things that these models do after every convolution are joined to it**, in `rten/src/optimize/fusions.rs`. rten rewrites a model's graph as it loads it, and joins a convolution with a scaling and an offset that follow it when there is a number for each channel. PP-OCRv5's models have one number for all of them, which now counts as well. And a value times its own hard sigmoid is one operator, `HardSwish`, which goes over the values once instead of twice. Together the two take 15 to 17 % off a read. The arithmetic is done in another order, so the results differ in the eighth digit. All 3,226 lines of the pages this was tried on came out the same, letter for letter.

**Loading a model leaves no threads behind**, in `rten/src/optimize.rs`. The rewriting works out the parts of a graph that never change by running them, and does it on rten's own pool, which starts a thread for every core and keeps them until the process ends. Here it is a pool of one thread that ends with the loading.

`[patch.crates-io]` in the root `Cargo.toml` puts this copy in the place of the published one. The two licence files come from the upstream repository, because the published crate leaves them out. The crates rten itself is made of (`rten-tensor`, `rten-simd` and the others) come from crates.io unchanged.

### Checking that nothing else differs

```bash
curl -L https://static.crates.io/crates/rten/rten-0.28.0.crate | tar -xz -C /tmp
diff -r /tmp/rten-0.28.0 vendor/rten
```

This prints the three changes, two tests of the second in `optimize/tests.rs`, and that the two licence files are only here. The download's SHA-256 is `68a8eceaf794b6a9cc37c59ea921031a51f527edce05293f72e795641556ca2c`, which is also what crates.io's index says.

### Updating it

1. Unpack the new version's `.crate` over `rten/`, after deleting what is there. Keep the two licence files.
2. Look at each of the three places. If it is still as it was, make the change again; the comment there says why.
3. Run rten's own tests with the change. They are in the upstream repository, not in the crate: check out the version's tag there, make the same change, and run `cargo test --release -p rten --lib`.
4. Change the version of `rten` and `rten-tensor` in `crates/ocr/Cargo.toml`. The two go together, and `rten` has to be the version that is here: cargo ignores a copy of any other version, with no more than a warning, and builds the published one.
5. Run `python3 build-aux/flatpak/cargo-sources.py`.
6. Read the same pages before and after with `cargo run --release --example read -p octosnap-ocr`, and compare the text and the time.

Dependabot leaves both alone for the same reason.

### When it can go

When a release of rten has a loop there that the compiler can vectorise, joins these operators, and starts no threads of its own to load a model. Then delete `rten/` and the `[patch.crates-io]` section, and depend on that release. Upstream's rules on AI (`AI_POLICY.md`) welcome a change made with its help from a person who understands it, explains it in their own words and answers for it, and refuse one from an agent. So offering these changes there is for a person to do.
