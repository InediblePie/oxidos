use crate::*;
use alloc::collections::BTreeMap;
use alloc::string::{String, ToString};
use alloc::{format, vec, vec::Vec};

#[derive(Default)]
struct TestEnv {
    vars: BTreeMap<String, String>,
    args: Vec<String>,
    ran: Vec<String>,
}

impl Env for TestEnv {
    fn var(&self, name: &str) -> Option<String> {
        match name {
            "?" => Some("0".into()),
            "#" => Some(format!("{}", self.args.len())),
            n if n.len() == 1 && n.as_bytes()[0].is_ascii_digit() => {
                let i = (n.as_bytes()[0] - b'0') as usize;
                if i == 0 { Some("sh".into()) } else { self.args.get(i - 1).cloned() }
            }
            _ => self.vars.get(name).cloned(),
        }
    }
    fn set_var(&mut self, name: &str, value: &str) {
        self.vars.insert(name.into(), value.into());
    }
    fn positional(&self) -> Vec<String> {
        self.args.clone()
    }
    fn command_output(&mut self, src: &str) -> String {
        self.ran.push(src.into());
        match src {
            "date" => "Monday\n".into(),
            "ls" => "a b\nc\n\n".into(),
            _ => String::new(),
        }
    }
    fn home(&self, user: &str) -> Option<String> {
        match user {
            "" => Some("/home/me".into()),
            "root" => Some("/root".into()),
            _ => None,
        }
    }
    fn read_dir(&self, path: &str) -> Option<Vec<String>> {
        match path {
            "." => Some(vec!["a.txt".into(), "b.txt".into(), "c.rs".into(), "my file".into()]),
            _ => None,
        }
    }
}

fn env() -> TestEnv {
    let mut e = TestEnv::default();
    e.vars.insert("X".into(), "5".into());
    e.vars.insert("EMPTY".into(), String::new());
    e.vars.insert("TWO".into(), "one  two".into());
    e.vars.insert("FILE".into(), "archive.tar.gz".into());
    e.vars.insert("STAR".into(), "*.rs".into());
    e.args = vec!["first".into(), "second arg".into()];
    e
}

/// Parse `line` as one simple command and expand its words.
fn args(line: &str) -> Vec<String> {
    args_in(line, &mut env())
}

fn args_in(line: &str, e: &mut TestEnv) -> Vec<String> {
    let list = parse(line).unwrap_or_else(|err| panic!("{line}: {err:?}"));
    let Cmd::Simple { words, .. } = &list[0].and_or.first.cmds[0] else { panic!("not simple: {line}") };
    expand_words(words, e).unwrap()
}

fn simple(c: &Cmd) -> (Vec<String>, &Vec<Redir>) {
    let Cmd::Simple { words, redirs, .. } = c else { panic!("not a simple command: {c:?}") };
    (expand_words(words, &mut env()).unwrap(), redirs)
}

#[test]
fn words_and_quotes() {
    assert_eq!(args("echo hello world"), ["echo", "hello", "world"]);
    assert_eq!(args("echo 'single $X' \"double $X\""), ["echo", "single $X", "double 5"]);
    assert_eq!(args(r#"echo a\ b "c\"d" 'e'"f"g"#), ["echo", "a b", "c\"d", "efg"]);
    assert_eq!(args("echo '' \"\" x"), ["echo", "", "", "x"]);
    assert_eq!(args("echo a # comment"), ["echo", "a"]);
    assert_eq!(args("echo a#b"), ["echo", "a#b"]);
    assert_eq!(args(r#"echo "\n" \$X "\$X""#), ["echo", "\\n", "$X", "$X"]);
}

#[test]
fn variables() {
    assert_eq!(args("echo $X ${X}th $?"), ["echo", "5", "5th", "0"]);
    assert_eq!(args("echo $UNSET x"), ["echo", "x"], "an unset variable vanishes");
    assert_eq!(args("echo \"$UNSET\" x"), ["echo", "", "x"], "but not inside quotes");
    assert_eq!(args("echo $TWO"), ["echo", "one", "two"], "unquoted values are split");
    assert_eq!(args("echo \"$TWO\""), ["echo", "one  two"]);
    assert_eq!(args("echo $ $"), ["echo", "$", "$"]);
    assert_eq!(args("echo a$X-b"), ["echo", "a5-b"]);
}

#[test]
fn parameter_operators() {
    assert_eq!(args("echo ${UNSET:-def} ${EMPTY:-def} ${X:-def}"), ["echo", "def", "def", "5"]);
    assert_eq!(args("echo ${X:+set} ${UNSET:+set} end"), ["echo", "set", "end"]);
    assert_eq!(args("echo ${#X} ${#FILE}"), ["echo", "1", "14"]);
    assert_eq!(args("echo ${FILE%.*} ${FILE%%.*} ${FILE#*.} ${FILE##*.}"), ["echo", "archive.tar", "archive", "tar.gz", "gz"]);
    assert_eq!(args("echo ${UNSET:-$X} ${UNSET:-a b}"), ["echo", "5", "a", "b"]);
    let mut e = env();
    assert_eq!(args_in("echo ${NEW:=made}", &mut e), ["echo", "made"]);
    assert_eq!(e.vars["NEW"], "made");
}

#[test]
fn positional_parameters() {
    assert_eq!(args("echo $1 $# $0"), ["echo", "first", "2", "sh"]);
    assert_eq!(args("echo \"$@\""), ["echo", "first", "second arg"]);
    assert_eq!(args("echo $@"), ["echo", "first", "second", "arg"]);
    assert_eq!(args("echo \"$*\""), ["echo", "first second arg"]);
    assert_eq!(args("echo \"<$@>\""), ["echo", "<first", "second arg>"]);
    let mut e = env();
    e.args.clear();
    assert_eq!(args_in("echo \"$@\" x", &mut e), ["echo", "x"], "\"$@\" with no parameters is no word");
}

#[test]
fn command_substitution_and_arithmetic() {
    assert_eq!(args("echo $(date) `date`"), ["echo", "Monday", "Monday"]);
    assert_eq!(args("echo $(ls)"), ["echo", "a", "b", "c"]);
    assert_eq!(args("echo \"$(ls)\""), ["echo", "a b\nc"]);
    assert_eq!(args("echo $((1 + 2 * X)) $(( (1+2)*3 ))"), ["echo", "11", "9"]);
    let mut e = env();
    args_in("echo $(echo $(inner) ')' \")\")", &mut e);
    assert_eq!(e.ran, ["echo $(inner) ')' \")\""], "nested parentheses and quotes are kept together");
}

#[test]
fn tilde_and_file_names() {
    assert_eq!(args("echo ~ ~/x ~root/y ~nobody a~b '~'"), ["echo", "/home/me", "/home/me/x", "/root/y", "~nobody", "a~b", "~"]);
    assert_eq!(args("echo *.txt"), ["echo", "a.txt", "b.txt"]);
    assert_eq!(args("echo '*.txt' \"*.txt\" \\*.txt"), ["echo", "*.txt", "*.txt", "*.txt"]);
    assert_eq!(args("echo *.nope"), ["echo", "*.nope"], "no match: the pattern stays");
    assert_eq!(args("echo $STAR \"$STAR\""), ["echo", "c.rs", "*.rs"]);
    assert_eq!(args("echo my*"), ["echo", "my file"], "a matched name with a space is one argument");
}

#[test]
fn pipelines_lists_and_operators() {
    let l = parse("a | b | c; d && e || f & g").unwrap();
    assert_eq!(l.len(), 3);
    assert_eq!(l[0].and_or.first.cmds.len(), 3);
    assert!(!l[0].background);
    assert_eq!(l[1].and_or.rest.iter().map(|r| r.0).collect::<Vec<_>>(), [true, false]);
    assert!(l[1].background);
    assert!(!l[2].background);
    let l = parse("! a\nb\n\n").unwrap();
    assert!(l[0].and_or.first.negate);
    assert_eq!(l.len(), 2);
    assert!(parse("").unwrap().is_empty());
    assert!(parse("  # only a comment\n").unwrap().is_empty());
}

#[test]
fn redirections() {
    let l = parse("cmd < in > out 2>> err 2>&1 >&2 &> all").unwrap();
    let (words, r) = simple(&l[0].and_or.first.cmds[0]);
    assert_eq!(words, ["cmd"]);
    let got: Vec<(u32, RedirKind, String)> = r.iter().map(|r| (r.fd, r.kind, expand_word(&r.target, &mut env()).unwrap())).collect();
    assert_eq!(
        got,
        [
            (0, RedirKind::In, "in".to_string()),
            (1, RedirKind::Out, "out".to_string()),
            (2, RedirKind::Append, "err".to_string()),
            (2, RedirKind::Dup, "1".to_string()),
            (1, RedirKind::Dup, "2".to_string()),
            (1, RedirKind::Out, "all".to_string()),
            (2, RedirKind::Dup, "1".to_string()),
        ]
    );
    // A number separated from the operator is an argument, not a handle.
    let l = parse("echo 2 > f").unwrap();
    let (words, r) = simple(&l[0].and_or.first.cmds[0]);
    assert_eq!(words, ["echo", "2"]);
    assert_eq!(r[0].fd, 1);
}

#[test]
fn assignments() {
    let l = parse("A=1 B=\"x $X\" cmd C=3").unwrap();
    let Cmd::Simple { assigns, words, .. } = &l[0].and_or.first.cmds[0] else { panic!() };
    assert_eq!(assigns.len(), 2);
    assert_eq!(assigns[0].0, "A");
    assert_eq!(expand_word(&assigns[1].1, &mut env()).unwrap(), "x 5");
    assert_eq!(expand_words(words, &mut env()).unwrap(), ["cmd", "C=3"]);
    let l = parse("X=").unwrap();
    let Cmd::Simple { assigns, words, .. } = &l[0].and_or.first.cmds[0] else { panic!() };
    assert!(words.is_empty());
    assert_eq!(expand_word(&assigns[0].1, &mut env()).unwrap(), "");
    // Not assignments: a bad name, or a quoted name.
    assert_eq!(args("1x=2"), ["1x=2"]);
    assert_eq!(args("'A'=2"), ["A=2"]);
}

#[test]
fn compound_commands() {
    let l = parse("if a; then b; elif c; then d; else e; fi > out").unwrap();
    let Cmd::If { clauses, otherwise, redirs } = &l[0].and_or.first.cmds[0] else { panic!() };
    assert_eq!((clauses.len(), otherwise.is_some(), redirs.len()), (2, true, 1));

    let l = parse("while a\ndo\n  b\n  c\ndone").unwrap();
    let Cmd::While { until, body, .. } = &l[0].and_or.first.cmds[0] else { panic!() };
    assert_eq!((*until, body.len()), (false, 2));

    let l = parse("for f in a b $X; do echo $f; done").unwrap();
    let Cmd::For { var, items, .. } = &l[0].and_or.first.cmds[0] else { panic!() };
    assert_eq!((var.as_str(), items.as_ref().unwrap().len()), ("f", 3));
    let l = parse("for f do echo $f; done").unwrap();
    assert!(matches!(&l[0].and_or.first.cmds[0], Cmd::For { items: None, .. }));

    let l = parse("{ a; b; } | ( c )").unwrap();
    assert!(matches!(&l[0].and_or.first.cmds[0], Cmd::Group { .. }));
    assert!(matches!(&l[0].and_or.first.cmds[1], Cmd::Subshell { .. }));

    let l = parse("case $X in a|b) one;; *.txt) two ;; *) three\nesac").unwrap();
    let Cmd::Case { arms, .. } = &l[0].and_or.first.cmds[0] else { panic!() };
    assert_eq!(arms.iter().map(|a| a.0.len()).collect::<Vec<_>>(), [2, 1, 1]);

    let l = parse("greet() { echo hi $1; }\ngreet you").unwrap();
    assert!(matches!(&l[0].and_or.first.cmds[0], Cmd::Func { name, .. } if name == "greet"));
    assert_eq!(l.len(), 2);

    // Keywords are only keywords where a command starts.
    assert_eq!(args("echo if then fi done"), ["echo", "if", "then", "fi", "done"]);
}

#[test]
fn incomplete_input_asks_for_more() {
    for src in ["echo 'abc", "echo \"abc", "echo $(ls", "if true; then", "while x; do y", "a |", "a &&", "for x in 1 2", "{ a;", "( a", "echo \\", "case x in", "f() {", "echo ${X"] {
        assert_eq!(parse(src), Err(ParseError::Incomplete), "{src}");
    }
}

#[test]
fn syntax_errors() {
    for src in ["fi", "a ; ; b", "| a", "a >", "if a; then b; done", ") x", "for 1x in a; do b; done", "a > > b", "echo ${}"] {
        match parse(src) {
            Err(ParseError::Syntax(_)) => {}
            // `a >` at the end of the input could still be continued.
            Err(ParseError::Incomplete) if src == "a >" => {}
            other => panic!("{src}: expected a syntax error, got {other:?}"),
        }
    }
}

#[test]
fn case_patterns_respect_quotes() {
    let l = parse("case x in '*') a;; *) b;; esac").unwrap();
    let Cmd::Case { arms, .. } = &l[0].and_or.first.cmds[0] else { panic!() };
    let p0 = expand_pattern(&arms[0].0[0], &mut env()).unwrap();
    let p1 = expand_pattern(&arms[1].0[0], &mut env()).unwrap();
    assert!(!glob::matches(&p0, "x") && glob::matches(&p0, "*"));
    assert!(glob::matches(&p1, "x"));
}
