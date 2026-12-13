# RustyLines

Count the lines of code in a folder, by language and by contributor, in an
interactive terminal view.

![RustyLines](RustyLines.png)

- **By language:** lines and files for each language, most lines first.
- **By contributor:** inside a git repository, every line is credited to whoever
  last changed it (git blame). Lines you have changed but not committed show as
  "Not committed yet", so the two tables always add up to the same total.
- **Skips what you skip:** anything your `.gitignore` lists (`node_modules`,
  `target`, build output) and hidden files and folders are left out, even when
  the folder is not a git repository.
- **Any text:** lines are counted from the bytes on disk, so files that are not
  UTF-8 are counted too.

## Install

Download the file for your system from the
[latest release](https://github.com/HakeemsGit/RustyLines/releases/latest),
unpack it, and put `rustylines` (or `rustylines.exe`) somewhere on your `PATH`.
Builds are made for Linux (x86-64 and ARM), macOS (Apple silicon and Intel) and
Windows (x86-64). `SHA256SUMS` lists each file's checksum.

Or build it with Rust 1.88 or newer:

```sh
cargo install --locked --git https://github.com/HakeemsGit/RustyLines
```

## Use

```sh
rustylines                     # the current folder
rustylines ~/code/my-project   # any folder
rustylines --theme rust        # the orange theme (the default is zinc)
rustylines --help
```

| Key | Does |
| --- | --- |
| Up / Down (or k / j) | Move through the focused table |
| Tab | Switch between the two tables |
| v | Show or hide details for the selected row |
| q or Esc | Quit |

The view needs a terminal at least 80 columns wide and 24 rows tall.

## Notes

- Languages are recognized by file extension; the list is in
  [`src/languages.rs`](src/languages.rs). Files with other extensions are not
  counted.
- Blaming every file takes a while on very large repositories.

## License

MIT
