DeepFilterNet's libDF at 7b14b895fe7fc42cab72b4a4c1e49c982bd6404b
(https://github.com/Rikorose/DeepFilterNet), used by `crates/favor-denoise`.

Changed: only what runs the net is kept (`lib.rs`, `tract.rs`); training, datasets, the C and
web interfaces, tests and the models built into the library are left out. The model is a file
of the image (`os-builder/fetch-denoise-model.sh`).
