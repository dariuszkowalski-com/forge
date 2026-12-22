use std::path::Path;

use anyhow::{Context, Result};
use async_trait::async_trait;
use forge_domain::{SyntaxError, ValidationRepository};
use tracing::{debug, warn};
use tree_sitter::{Language, Node, Parser};

/// Files larger than this are not validated, to keep writes and patches fast.
const MAX_CONTENT_BYTES: usize = 1024 * 1024;

/// Maximum number of syntax errors reported for a single file.
const MAX_ERRORS: usize = 10;

/// Maximum number of characters of source code quoted in an error message.
const MAX_SNIPPET_CHARS: usize = 40;

/// Validates file syntax in-process using Tree-sitter grammars.
///
/// File content never leaves the machine. Unsupported file types, and formats
/// that the available grammars are known to misjudge, are treated as valid.
#[derive(Debug, Default, Clone, Copy)]
pub struct LocalValidationRepository;

#[async_trait]
impl ValidationRepository for LocalValidationRepository {
    async fn validate_file(
        &self,
        path: impl AsRef<Path> + Send,
        content: &str,
    ) -> Result<Vec<SyntaxError>> {
        let path = path.as_ref();
        let languages = languages(path, content);
        if languages.is_empty() || content.len() > MAX_CONTENT_BYTES {
            debug!(path = %path.display(), "Syntax validation skipped");
            return Ok(vec![]);
        }

        let source = content.to_string();
        let errors = tokio::task::spawn_blocking(move || validate(&languages, &source))
            .await
            .context("Syntax validation task failed")??;

        if !errors.is_empty() {
            warn!(
                path = %path.display(),
                error_count = errors.len(),
                "Syntax validation failed"
            );
        }
        Ok(errors)
    }
}

/// Returns the grammars that apply to a file. Content is valid if it matches
/// any of them; an empty list means that the file must not be validated.
fn languages(path: &Path, content: &str) -> Vec<Language> {
    let Some(extension) = path.extension().and_then(|ext| ext.to_str()) else {
        return vec![];
    };

    match extension.to_lowercase().as_str() {
        "rs" => vec![tree_sitter_rust::LANGUAGE.into()],
        "py" => vec![tree_sitter_python::LANGUAGE.into()],
        "c" => vec![tree_sitter_c::LANGUAGE.into()],
        // Headers do not reveal whether they belong to C or C++
        "h" => vec![
            tree_sitter_c::LANGUAGE.into(),
            tree_sitter_cpp::LANGUAGE.into(),
        ],
        "cpp" | "cc" | "cxx" | "c++" => vec![tree_sitter_cpp::LANGUAGE.into()],
        "cs" | "csx" => vec![tree_sitter_c_sharp::LANGUAGE.into()],
        "css" => vec![tree_sitter_css::LANGUAGE.into()],
        "go" => vec![tree_sitter_go::LANGUAGE.into()],
        "java" => vec![tree_sitter_java::LANGUAGE.into()],
        "rb" => vec![tree_sitter_ruby::LANGUAGE.into()],
        "scala" => vec![tree_sitter_scala::LANGUAGE.into()],
        "js" | "jsx" | "mjs" | "cjs" => vec![tree_sitter_javascript::LANGUAGE.into()],
        "ts" => vec![tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into()],
        "tsx" => vec![tree_sitter_typescript::LANGUAGE_TSX.into()],
        "php" => vec![tree_sitter_php::LANGUAGE_PHP.into()],
        "swift" => vec![tree_sitter_swift::LANGUAGE.into()],
        "kt" | "kts" => vec![tree_sitter_kotlin_ng::LANGUAGE.into()],
        "dart" => vec![tree_sitter_dart::language()],
        "toml" => vec![tree_sitter_toml_ng::LANGUAGE.into()],
        "html" | "htm" | "xhtml" => vec![tree_sitter_html::LANGUAGE.into()],
        "md" | "markdown" => vec![tree_sitter_md::LANGUAGE.into()],
        "ps1" | "psm1" | "psd1" => vec![tree_sitter_powershell::LANGUAGE.into()],
        "yml" | "yaml" if !is_templated(content) => vec![tree_sitter_yaml::LANGUAGE.into()],
        "sql" if !is_templated(content) => vec![tree_sitter_sequel::LANGUAGE.into()],
        "json" if !is_json_with_comments(path) => vec![tree_sitter_json::LANGUAGE.into()],
        "sh" | "bash" if !has_foreign_shebang(content) => vec![tree_sitter_bash::LANGUAGE.into()],
        _ => vec![],
    }
}

/// Detects Helm, Jinja and similar templates, which are not valid on their own.
fn is_templated(content: &str) -> bool {
    content.contains("{{") || content.contains("{%")
}

/// Detects `.json` files whose consumers accept comments and trailing commas.
fn is_json_with_comments(path: &Path) -> bool {
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().to_lowercase())
        .unwrap_or_default();

    name.starts_with("tsconfig")
        || name.starts_with("jsconfig")
        || name == "devcontainer.json"
        || name == ".eslintrc.json"
        || path
            .parent()
            .and_then(Path::file_name)
            .is_some_and(|parent| parent == ".vscode" || parent == ".devcontainer")
}

/// Detects scripts written for shells that the Bash grammar cannot parse.
fn has_foreign_shebang(content: &str) -> bool {
    content.lines().next().is_some_and(|line| {
        line.starts_with("#!") && (line.contains("zsh") || line.contains("fish"))
    })
}

/// Parses content with each grammar until one accepts it, otherwise returns the
/// errors reported by the first grammar.
fn validate(languages: &[Language], content: &str) -> Result<Vec<SyntaxError>> {
    let mut first_errors = None;
    for language in languages {
        let mut parser = Parser::new();
        parser
            .set_language(language)
            .context("Failed to load the syntax grammar")?;
        let tree = parser
            .parse(content, None)
            .context("Syntax parser returned no result")?;

        let errors = collect_errors(tree.root_node(), content);
        if errors.is_empty() {
            return Ok(errors);
        }
        first_errors.get_or_insert(errors);
    }
    Ok(first_errors.unwrap_or_default())
}

/// Collects the most specific errors of a syntax tree in source order.
fn collect_errors(root: Node<'_>, content: &str) -> Vec<SyntaxError> {
    let mut errors = Vec::new();
    // An explicit stack is used because the depth of the tree is controlled by
    // the input
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        if errors.len() == MAX_ERRORS {
            break;
        }
        if !node.has_error() && !node.is_missing() {
            continue;
        }

        let nested: Vec<_> = node
            .children(&mut node.walk())
            .filter(|child| child.has_error() || child.is_missing())
            .collect();
        if nested.is_empty() {
            errors.push(syntax_error(node, content));
        } else {
            stack.extend(nested.into_iter().rev());
        }
    }
    errors
}

/// Converts an error node to a domain error with a 1-based character position.
fn syntax_error(node: Node<'_>, content: &str) -> SyntaxError {
    let position = node.start_position();
    let bytes = content.as_bytes();
    let line_start = node.start_byte().saturating_sub(position.column);
    let prefix = bytes
        .get(line_start..node.start_byte())
        .map(String::from_utf8_lossy)
        .unwrap_or_default();

    let message = if node.is_missing() {
        format!("Missing `{}`", node.kind())
    } else {
        let text = bytes
            .get(node.byte_range())
            .map(String::from_utf8_lossy)
            .unwrap_or_default();
        let line = text.trim().lines().next().unwrap_or_default();
        let snippet: String = line.chars().take(MAX_SNIPPET_CHARS).collect();
        if snippet.is_empty() {
            "Syntax error".to_string()
        } else {
            format!("Syntax error near `{snippet}`")
        }
    };

    SyntaxError {
        line: position.row as u32 + 1,
        column: prefix.chars().count() as u32 + 1,
        message,
    }
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    async fn fixture(path: &str) -> String {
        forge_test_kit::fixture(&format!(
            "{}/src/fixtures/syntax/{path}",
            env!("CARGO_MANIFEST_DIR")
        ))
        .await
    }

    async fn errors(path: &str, content: &str) -> Vec<SyntaxError> {
        LocalValidationRepository
            .validate_file(path, content)
            .await
            .unwrap()
    }

    /// Fixture directory, fixture extension and all file extensions using it
    const LANGUAGES: &[(&str, &str, &[&str])] = &[
        ("bash", "sh", &["sh", "bash"]),
        ("c", "c", &["c", "h"]),
        ("c_sharp", "cs", &["cs", "csx", "CS"]),
        ("cpp", "cpp", &["cpp", "cc", "cxx", "c++", "h"]),
        ("css", "css", &["css"]),
        ("dart", "dart", &["dart"]),
        ("go", "go", &["go"]),
        ("html", "html", &["html", "htm", "xhtml"]),
        ("java", "java", &["java"]),
        ("javascript", "js", &["js", "mjs", "cjs", "jsx"]),
        ("json", "json", &["json"]),
        ("jsx", "jsx", &["jsx", "js"]),
        ("kotlin", "kt", &["kt", "kts"]),
        ("markdown", "md", &["md", "markdown"]),
        ("php", "php", &["php"]),
        ("powershell", "ps1", &["ps1", "psm1", "psd1"]),
        ("python", "py", &["py"]),
        ("ruby", "rb", &["rb"]),
        ("rust", "rs", &["rs"]),
        ("scala", "scala", &["scala"]),
        ("sql", "sql", &["sql"]),
        ("swift", "swift", &["swift"]),
        ("toml", "toml", &["toml"]),
        ("tsx", "tsx", &["tsx"]),
        ("typescript", "ts", &["ts"]),
        ("yaml", "yaml", &["yaml", "yml"]),
    ];

    #[tokio::test]
    async fn test_valid_files_have_no_errors() {
        for (dir, fixture_ext, extensions) in LANGUAGES {
            let content = fixture(&format!("{dir}/valid.{fixture_ext}")).await;
            for ext in *extensions {
                let actual = errors(&format!("test.{ext}"), &content).await;
                let expected = vec![];
                assert_eq!(actual, expected, "{dir} as .{ext}");
            }
        }
    }

    #[tokio::test]
    async fn test_invalid_files_have_errors() {
        for (dir, fixture_ext, extensions) in LANGUAGES {
            let content = fixture(&format!("{dir}/invalid.{fixture_ext}")).await;
            for ext in *extensions {
                let actual = errors(&format!("test.{ext}"), &content).await;
                assert!(!actual.is_empty(), "{dir} as .{ext}");
                assert!(actual.len() <= MAX_ERRORS, "{dir} as .{ext}");
            }
        }
    }

    #[tokio::test]
    async fn test_error_position_is_one_based_and_counted_in_characters() {
        let fixture = "{\n  \"zażółć\": 1 1\n}";

        let actual = errors("test.json", fixture).await;

        let expected = vec![SyntaxError {
            line: 2,
            column: 15,
            message: "Syntax error near `1`".to_string(),
        }];
        assert_eq!(actual, expected);
    }

    #[tokio::test]
    async fn test_missing_token_is_reported() {
        let actual = errors("test.rs", "fn main() { let x = 1 }").await;

        let expected =
            vec![SyntaxError { line: 1, column: 22, message: "Missing `;`".to_string() }];
        assert_eq!(actual, expected);
    }

    #[tokio::test]
    async fn test_number_of_errors_is_limited() {
        let fixture = "fn f() { let = ; }\n".repeat(50);

        let actual = errors("test.rs", &fixture).await.len();

        let expected = MAX_ERRORS;
        assert_eq!(actual, expected);
    }

    #[tokio::test]
    async fn test_deeply_nested_content_does_not_overflow_the_stack() {
        let fixture = "[".repeat(100_000);

        let actual = errors("test.json", &fixture).await;

        assert!(!actual.is_empty());
    }

    #[tokio::test]
    async fn test_unsupported_files_are_skipped() {
        let fixture = "{{{ ((( not valid anywhere";
        for path in [
            "Makefile",
            "test",
            "test.txt",
            "test.unknown",
            "test.fish",
            "test.zsh",
            "test.jsonc",
        ] {
            let actual = errors(path, fixture).await;
            let expected = vec![];
            assert_eq!(actual, expected, "{path}");
        }
    }

    #[tokio::test]
    async fn test_json_with_comments_is_skipped() {
        let fixture = "{\n  // comment\n  \"a\": [1,],\n}";
        for path in [
            "tsconfig.json",
            "app/tsconfig.build.json",
            "jsconfig.json",
            ".vscode/settings.json",
            ".devcontainer/devcontainer.json",
        ] {
            let actual = errors(path, fixture).await;
            let expected = vec![];
            assert_eq!(actual, expected, "{path}");
        }
        assert!(!errors("data.json", fixture).await.is_empty());
    }

    #[tokio::test]
    async fn test_templates_and_foreign_shells_are_skipped() {
        for (path, fixture) in [
            (
                "chart.yaml",
                "{{- if .Values.on }}\na: {{ .Values.a }}\n{{- end }}",
            ),
            ("model.sql", "select * from {{ ref('orders') }}"),
            ("run.sh", "#!/usr/bin/env fish\nif true\n  echo hi\nend"),
        ] {
            let actual = errors(path, fixture).await;
            let expected = vec![];
            assert_eq!(actual, expected, "{path}");
        }
    }

    #[tokio::test]
    async fn test_large_files_are_skipped() {
        let fixture = "[".repeat(MAX_CONTENT_BYTES + 1);

        let actual = errors("test.json", &fixture).await;

        let expected = vec![];
        assert_eq!(actual, expected);
    }
}
