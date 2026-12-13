//! Which language a file is written in, from its extension.

/// Returns the language for a file extension, or `None` when RustyLines does
/// not count files with that extension.
pub fn language_for_extension(extension: &str) -> Option<&'static str> {
    let language = match extension {
        "rs" => "Rust",
        "go" => "Go",
        "js" | "mjs" | "cjs" => "JavaScript",
        "jsx" => "JSX",
        "ts" | "mts" | "cts" => "TypeScript",
        "tsx" => "TSX",
        "py" => "Python",
        "java" => "Java",
        "c" => "C",
        "cpp" | "cc" | "cxx" => "C++",
        "h" => "C/C++ Header",
        "hpp" | "hh" | "hxx" => "C++ Header",
        "cs" => "C#",
        "html" => "HTML",
        "css" => "CSS",
        "scss" => "SCSS",
        "vue" => "Vue",
        "svelte" => "Svelte",
        "md" => "Markdown",
        "json" => "JSON",
        "yml" | "yaml" => "YAML",
        "toml" => "TOML",
        "xml" => "XML",
        "sh" => "Shell Script",
        "bat" => "Batch Script",
        "ps1" => "PowerShell Script",
        "sql" => "SQL",
        "rb" => "Ruby",
        "php" => "PHP",
        "swift" => "Swift",
        "kt" | "kts" => "Kotlin",
        "scala" => "Scala",
        "lua" => "Lua",
        "pl" => "Perl",
        "r" | "R" => "R",
        "dart" => "Dart",
        "erl" => "Erlang",
        "ex" | "exs" => "Elixir",
        "hs" => "Haskell",
        "zig" => "Zig",
        "nix" => "Nix",
        _ => return None,
    };
    Some(language)
}

#[cfg(test)]
mod tests {
    use super::language_for_extension;

    #[test]
    fn known_extensions_map_to_their_language() {
        assert_eq!(language_for_extension("rs"), Some("Rust"));
        assert_eq!(language_for_extension("tsx"), Some("TSX"));
        assert_eq!(language_for_extension("yaml"), Some("YAML"));
        assert_eq!(language_for_extension("yml"), Some("YAML"));
    }

    #[test]
    fn unknown_extensions_are_not_counted() {
        assert_eq!(language_for_extension("png"), None);
        assert_eq!(language_for_extension("lock"), None);
        assert_eq!(language_for_extension(""), None);
    }
}
