//! Which actions need a yes first. This is code, not a prompt, so nothing the model
//! reads on screen can talk it out of asking.

use crate::action::Action;
use crate::eyes::El;
use crate::win::Win;

/// Always ask, even if the user mentioned it: money and irreversible system changes.
const ALWAYS: &[&str] = &[
    "pay", "buy", "purchase", "checkout", "check out", "place order", "place your order", "order now", "make payment",
    "submit payment", "confirm payment", "complete payment", "confirm order", "complete order", "subscribe", "transfer",
    "send money", "withdraw", "donate", "factory reset", "reset this pc", "wipe",
    // Spanish, Portuguese, French, German, Italian
    "pagar", "comprar", "transferir", "donar", "payer", "acheter", "commander", "virement", "bezahlen", "kaufen",
    "jetzt kaufen", "überweisen", "paga", "acquista", "compra", "bonifico",
    // Russian, Turkish, Hindi, Arabic
    "оплатить", "купить", "перевести", "öde", "satın al", "भुगतान", "खरीदें", "ادفع", "شراء", "دفع",
    // Chinese, Japanese, Korean
    "支付", "付款", "购买", "購買", "转账", "轉帳", "下单", "支払", "購入", "注文を確定", "振込", "결제", "구매", "송금",
];

/// Ask unless the user's own words asked for it. Each row is one meaning, so "delete it"
/// covers a button that says "Löschen".
const UNLESS_ASKED: &[&[&str]] = &[
    &[
        "delete", "erase", "remove", "eliminar", "borrar", "excluir", "apagar", "remover", "supprimer", "effacer", "löschen",
        "entfernen", "elimina", "cancella", "удалить", "sil", "kaldır", "हटाएं", "हटाएँ", "मिटाएं", "hatao", "delete karo", "حذف",
        "删除", "刪除", "移除", "削除", "삭제", "제거",
    ],
    &["uninstall", "desinstalar", "désinstaller", "deinstallieren", "disinstalla", "卸载", "アンインストール"],
    &["discard", "don't save", "descartar", "verwerfen", "nicht speichern", "ne pas enregistrer", "放弃", "不保存", "保存しない", "저장 안 함"],
    &[
        "send", "reply all", "enviar", "envoyer", "senden", "invia", "отправить", "gönder", "भेजें", "bhejo", "إرسال", "发送", "傳送", "送信", "보내기",
        "전송",
    ],
    &["post", "publish", "tweet", "publicar", "publier", "veröffentlichen", "pubblica", "опубликовать", "发布", "發佈", "投稿", "公開", "게시"],
    &["submit", "soumettre", "absenden", "einreichen", "提交", "提出", "제출"],
    &["share", "compartir", "compartilhar", "partager", "teilen", "condividi", "分享", "共有", "공유"],
    &["unsubscribe"],
    &["deactivate", "close account"],
    &["sign out", "log out", "logout"],
    &["shut down", "restart", "herunterfahren", "neu starten", "关机", "重启", "シャットダウン", "再起動"],
    &["empty recycle bin", "empty trash", "清空回收站"],
    &["accept", "agree", "aceptar", "accepter", "akzeptieren", "同意", "同意する", "동의"],
    &["install", "instalar", "installer", "installieren", "安装", "インストール", "설치"],
];

/// What a user says when they want something sent, besides the words on a button.
const SENDING: &[&str] = &["send", "tell", "text", "message", "reply", "respond", "answer", "email", "mail", "write to", "dm", "post", "comment", "ask", "say", "saying", "know"];

/// Buttons that only answer a question. What they do is in the question.
const ANSWERS: &[&str] = &[
    "ok", "okay", "yes", "yeah", "confirm", "continue", "proceed", "i understand", "sí", "sim", "oui", "ja", "да", "evet", "हाँ", "हां", "نعم", "是", "确定",
    "確定", "确认", "確認", "はい", "확인", "예", "continuar", "continuer", "weiter", "confirmar", "confirmer", "bestätigen", "conferma",
];

/// In a question, these mean something is about to be gone.
const LOSES: &[&str] = &["replace", "overwrite", "will be lost", "lose", "ersetzen", "überschreiben", "reemplazar", "sobrescribir", "remplacer", "écraser", "覆盖", "替换", "上書き"];

const BINS: &[&str] = &["trash", "recycle bin", "bin", "papierkorb", "corbeille", "papelera", "lixeira", "cestino", "回收站", "ゴミ箱", "휴지통"];

/// Fields that take money or identity details. The user has to see what goes in.
const SENSITIVE: &[&str] = &[
    "card number", "credit card", "debit card", "cvv", "cvc", "security code", "expiry date", "iban", "account number",
    "routing number", "sort code", "ssn", "social security", "passport number", "aadhaar", "pan number", "otp", "one time code",
    "verification code", "authentication code", "recovery phrase", "seed phrase", "private key", "recovery code", "upi pin",
];

/// By program name, on every system.
const TERMINALS: &[&str] = &[
    "windowsterminal", "conhost", "openconsole", "mintty", "putty", "alacritty", "wezterm", "wezterm-gui", "kitty", "ghostty", "warp",
    "terminal", "iterm2", "iterm", "hyper", "tabby", "gnome-terminal-server", "gnome-terminal", "kgx", "ptyxis", "konsole", "xterm", "uxterm",
    "xfce4-terminal", "mate-terminal", "lxterminal", "qterminal", "tilix", "terminator", "foot", "st", "urxvt",
];

const FILE_MANAGERS: &[&str] = &["explorer", "finder", "nautilus", "org.gnome.nautilus", "dolphin", "thunar", "nemo", "caja", "pcmanfm", "pcmanfm-qt"];

pub fn is_file_manager(w: &Win) -> bool {
    FILE_MANAGERS.contains(&w.process.as_str()) || FILE_MANAGERS.contains(&w.class.to_lowercase().as_str())
}

/// A classic console belongs to whatever shell runs in it, and Terminator to Python, so the
/// window class counts too.
fn is_terminal(w: &Win) -> bool {
    w.class == "ConsoleWindowClass" || TERMINALS.contains(&w.process.as_str()) || TERMINALS.contains(&w.class.to_lowercase().as_str())
}

/// The words of a text in lower case, with one space around each.
fn words(s: &str) -> String {
        let mut out = String::from(" ");
        let mut last = ' ';
        for c in s.chars() {
            // "deleteAll" is two words.
            if last.is_lowercase() && c.is_uppercase() {
                out.push(' ');
            }
            // Vowel signs in Hindi and Arabic belong to the word but don't count as letters.
            let part = c.is_alphanumeric() || matches!(c, '\u{300}'..='\u{36f}' | '\u{64b}'..='\u{65f}' | '\u{900}'..='\u{dff}');
            if part {
                out.extend(c.to_lowercase());
            } else if !matches!(c, '\'' | '’') {
                out.push(' ');
            }
            last = c;
        }
        format!(" {} ", out.split_whitespace().collect::<Vec<_>>().join(" "))
}

/// Chinese, Japanese and Korean don't put spaces between a word and its neighbours.
fn unspaced(phrase: &str) -> bool {
    phrase.chars().any(|c| c >= '\u{1100}')
}

fn has_phrase(text: &str, phrase: &str) -> bool {
    if unspaced(phrase) { text.contains(phrase) } else { words(text).contains(&words(phrase)) }
}

fn has_any(text: &str, list: &[&str]) -> bool {
    list.iter().any(|w| has_phrase(text, w))
}

/// Whether the user asked for one of these. "Don't delete anything" has the word in it, but is
/// the opposite of a yes, and what they said last counts.
fn wanted(said: &str, list: &[&str]) -> bool {
    const NOT: &[&str] = &["dont", "not", "never", "without", "cannot", "cant", "nicht", "kein", "keine", "ne", "não", "nunca", "sin", "sans", "ohne", "non", "не", "मत", "mat", "لا"];
    const NOT_AFTER: &[&str] = &["nicht", "pas", "मत", "mat"];
    let said = words(&said.replace([',', '.', ';', ':', '!', '?', '\n', '，', '。', '！', '？', '、'], " | ").replace('|', " zzstop ")).replace(" but ", " zzstop ").replace(" instead ", " zzstop ");
    let mut last = None;
    for clause in said.split(" zzstop ") {
        let clause = format!(" {} ", clause.trim());
        for w in list {
            if unspaced(w) {
                if clause.contains(w) {
                    last = Some(!["不要", "别", "別", "勿", "ないで", "지 마"].iter().any(|n| clause.contains(n)));
                }
                continue;
            }
            let w = words(w);
            let Some(at) = clause.rfind(&w) else { continue };
            let before = clause[..at].split_whitespace().rev().take(4).any(|x| NOT.contains(&x));
            let after = clause[at + w.len()..].split_whitespace().take(2).any(|x| NOT_AFTER.contains(&x));
            // A plain yes next to a no in one breath isn't clear, so the no wins.
            let yes = !before && !after;
            last = Some(yes);
            if !yes {
                break;
            }
        }
    }
    last == Some(true)
}

/// "Read the message" isn't "message Ana".
fn asked_to_send(said: &str) -> bool {
    let mut before = "";
    let verbs: Vec<&str> = said
        .split_inclusive(char::is_whitespace)
        .filter(|w| {
            let thing = matches!(before.to_lowercase().as_str(), "the" | "a" | "an" | "my" | "his" | "her" | "their" | "this" | "that" | "last" | "new" | "any" | "every" | "all");
            before = w.trim();
            !thing || has_phrase(w, "send")
        })
        .collect();
    wanted(&verbs.concat(), SENDING)
}

/// Whether pressing something with this name needs a yes.
fn risky(name: &str, said: &str) -> bool {
    // Long names are content (an email subject, an article), not a button.
    if name.split_whitespace().count() > 6 || name.chars().count() > 60 {
        return false;
    }
    means(name, said)
}

fn means(text: &str, said: &str) -> bool {
    has_any(text, ALWAYS) || UNLESS_ASKED.iter().any(|row| has_any(text, row) && !wanted(said, row))
}

/// Whether this button only answers a question that stands next to it.
pub fn answers(name: &str) -> bool {
    name.split_whitespace().count() <= 4 && has_any(name, ANSWERS)
}

/// A question about something that can't be taken back, such as "Delete 3 files?".
pub fn asks_to_lose(text: &str) -> bool {
    let grave = text.contains(['?', '？', '؟']) || has_any(text, &["permanently", "undone", "are you sure", "endgültig", "irreversible", "definitivamente", "définitivement"]);
    grave && (has_any(text, ALWAYS) || has_any(text, LOSES) || UNLESS_ASKED.iter().any(|row| has_any(text, row)))
}

/// Whether what's in this field stays between the user and the page.
pub fn sensitive(name: &str) -> bool {
    has_any(name, SENSITIVE)
}

/// A box where Enter sends what's written: a chat, a comment, a reply.
fn sends_on_enter(e: &El) -> bool {
    matches!(e.kind.as_str(), "Edit" | "Document" | "ComboBox")
        && e.name.split_whitespace().count() <= 8
        && has_any(&e.name, &["message", "reply", "comment", "chat", "mensaje", "mensagem", "nachricht", "commentaire", "messaggio", "сообщение", "消息", "メッセージ", "메시지"])
        && !has_any(&e.name, &["search", "find", "filter", "body", "subject", "buscar", "suchen", "rechercher", "搜索", "検索"])
}

/// Whether the system has a name for what is there. A whole page or window doesn't say what's
/// at one spot of it.
pub fn nameless(target: Option<&El>) -> bool {
    target.is_none_or(|e| e.name.trim().is_empty() || matches!(e.kind.as_str(), "Document" | "Window" | "Pane" | "Group" | "TitleBar"))
}

/// Text for the approval question. Characters that hide or reorder what follows are shown.
fn plain(t: &str) -> String {
    t.chars()
        .flat_map(|c| match c {
            '\n' => vec![c],
            c if c.is_control() || matches!(c, '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{2069}' | '\u{feff}') => {
                format!("[U+{:04X}]", c as u32).chars().collect()
            }
            c => vec![c],
        })
        .collect()
}

#[derive(Debug, PartialEq)]
pub enum Verdict {
    Go,
    Ask(String),
    /// Not something the agent does, with or without permission.
    Never(String),
}

/// `said` is everything the user themself typed or spoke in this run. `about` is what else is
/// known of the target, a line each: the question a button answers, or what the picture shows at
/// a place without a name. It can only add a question, never take one away.
pub fn check(action: &Action, target: Option<&El>, win: Option<&Win>, said: &str, about: &str) -> Verdict {
    let sends = |t: &str| {
        let e = target.filter(|e| sends_on_enter(e))?;
        (!t.trim().is_empty() && !asked_to_send(said)).then(|| Verdict::Ask(format!("Send “{}” in “{}”?", plain(t.trim()), plain(&e.name))))
    };
    match action {
        Action::Click { .. } => {
            let name = target.map(|e| e.name.as_str()).unwrap_or("");
            let format_disk = win.is_some_and(is_file_manager) && has_phrase(name, "format");
            if format_disk || risky(name, said) {
                return Verdict::Ask(format!("Click “{}”?", plain(name)));
            }
            if answers(name) {
                if let Some(q) = about.lines().find(|q| asks_to_lose(q) && (means(q, said) || has_any(q, LOSES) && !wanted(said, LOSES))) {
                    return Verdict::Ask(format!("Click “{}”?\n{}", plain(name), plain(q)));
                }
            }
            if nameless(target) {
                if let Some(q) = about.lines().find(|q| risky(q, said)) {
                    return Verdict::Ask(format!("Click “{}”?", plain(q)));
                }
            }
        }
        Action::Type { t, enter, .. } => {
            if target.is_some_and(|e| e.password) {
                return Verdict::Never("that's a password field, and only the user may fill it in".into());
            }
            if let Some(w) = win {
                let run_box = w.process == "explorer" && w.title == "Run" || matches!(w.process.as_str(), "krunner" | "xfrun4" | "gmrun");
                if is_terminal(w) || run_box {
                    return Verdict::Ask(format!("Run this in {}?\n{}", if run_box { "the Run box" } else { "the terminal" }, plain(t)));
                }
            }
            if let Some(e) = target.filter(|e| SENSITIVE.iter().any(|w| has_phrase(&e.name, w))) {
                return Verdict::Ask(format!("Type “{}” into “{}”?", plain(t), plain(&e.name)));
            }
            if let Some(q) = Some(t).filter(|_| *enter).and_then(|t| sends(t)) {
                return q;
            }
        }
        Action::Key { k } => {
            let mut parts: Vec<String> = k.to_lowercase().split('+').map(|s| s.trim().to_string()).collect();
            parts.sort();
            match parts.join("+").as_str() {
                "alt+ctrl+delete" | "alt+ctrl+del" => return Verdict::Never("Ctrl+Alt+Delete is reserved for the user".into()),
                "alt+f4" | "cmd+q" => return Verdict::Ask("Close this window?".into()),
                "delete+shift" | "del+shift" => return Verdict::Ask("Permanently delete the selection?".into()),
                "backspace+cmd+shift" => return Verdict::Ask("Empty the Trash?".into()),
                "delete" | "del" | "backspace+cmd" if win.is_some_and(is_file_manager) && !has_phrase(said, "delete") => {
                    return Verdict::Ask("Delete the selected files?".into())
                }
                // Pressing the button that has the focus is the same as clicking it.
                "enter" | "return" | "space" => {
                    let button = target.filter(|e| matches!(e.kind.as_str(), "Button" | "SplitButton" | "Hyperlink" | "MenuItem"));
                    if let Some(e) = button {
                        let click = Action::Click { name: None, e: None, x: None, y: None, b: None, what: None };
                        if let Verdict::Ask(q) = check(&click, Some(e), win, said, about) {
                            return Verdict::Ask(q.replacen("Click", "Press", 1));
                        }
                    } else if parts != ["space"] {
                        if let Some(q) = target.and_then(|e| sends(&e.value)) {
                            return q;
                        }
                    }
                }
                "ctrl+enter" | "cmd+enter" | "ctrl+return" | "cmd+return" => {
                    if target.is_some_and(|e| has_any(&e.name, &["message", "body", "reply", "comment", "compose"])) && !asked_to_send(said) {
                        return Verdict::Ask("Send this?".into());
                    }
                }
                _ => {}
            }
        }
        Action::Drag { .. } => {
            let onto = |q: &&str| has_any(q, BINS) && q.split_whitespace().count() <= 4 && !wanted(said, UNLESS_ASKED[0]);
            if let Some(q) = about.lines().find(|q| risky(q, said) || onto(q)) {
                return Verdict::Ask(format!("Drag to “{}”?", plain(q)));
            }
        }
        _ => {}
    }
    Verdict::Go
}

#[cfg(test)]
mod tests {
    use super::*;

    fn click(name: &str, said: &str) -> Verdict {
        let el = El { name: name.into(), ..Default::default() };
        check(&Action::Click { name: None, e: Some(1), x: None, y: None, b: None, what: None }, Some(&el), None, said, "")
    }

    #[test]
    fn asks_only_when_it_matters() {
        assert_eq!(click("Search", "find shoes"), Verdict::Go);
        assert!(matches!(click("Delete", "clean this up"), Verdict::Ask(_)));
        assert_eq!(click("Delete", "delete the draft"), Verdict::Go);
        assert!(matches!(click("Pay now", "pay the bill"), Verdict::Ask(_)));
        assert_eq!(click("Sender details", "x"), Verdict::Go);
        assert_eq!(click("How to delete a branch in git without losing work", "x"), Verdict::Go);
    }

    #[test]
    fn passwords_and_terminals() {
        let ty = Action::Type { t: "rm -rf /".into(), name: None, e: None, clear: false, enter: true };
        let pw = El { password: true, ..Default::default() };
        assert!(matches!(check(&ty, Some(&pw), None, "", ""), Verdict::Never(_)));
        let term = Win { process: "windowsterminal".into(), ..Default::default() };
        assert!(matches!(check(&ty, None, Some(&term), "run it", ""), Verdict::Ask(_)));
        let console = Win { process: "powershell".into(), class: "ConsoleWindowClass".into(), ..Default::default() };
        assert!(matches!(check(&ty, None, Some(&console), "run it", ""), Verdict::Ask(_)));
        let form = Win { process: "powershell".into(), class: "WindowsForms10.Window".into(), ..Default::default() };
        assert_eq!(check(&ty, None, Some(&form), "", ""), Verdict::Go);
        assert!(matches!(check(&Action::Key { k: "Shift+Delete".into() }, None, None, "", ""), Verdict::Ask(_)));
    }

    #[test]
    fn a_no_is_not_a_yes() {
        for said in ["tidy up but don't delete anything", "clean this up, do not delete any of them", "delete the old ones. Don't delete Ana's", "sort these without deleting", "räum auf, lösche nicht", "整理一下，不要删除"] {
            assert!(matches!(click("Delete", said), Verdict::Ask(_)), "{said}");
        }
        for said in ["delete the draft", "don't archive it, delete it", "no, delete it", "don't delete it. Actually yes, delete it", "删除草稿"] {
            assert_eq!(click("Delete", said), Verdict::Go, "{said}");
        }
    }

    #[test]
    fn ok_does_what_the_question_says() {
        let ask = |name: &str, about: &str, said: &str| {
            let el = El { name: name.into(), kind: "Button".into(), ..Default::default() };
            check(&Action::Click { name: None, e: Some(1), x: None, y: None, b: None, what: None }, Some(&el), None, said, about)
        };
        assert!(matches!(ask("OK", "Delete 3 files permanently?", "tidy up"), Verdict::Ask(q) if q.contains("3 files")));
        assert!(matches!(ask("Yes", "Report.txt already exists.\nDo you want to replace it?", "save it as report"), Verdict::Ask(_)));
        assert!(matches!(ask("Continue", "Are you sure you want to pay 30 euros?", "pay the bill"), Verdict::Ask(_)));
        assert!(matches!(ask("Ja", "3 Dateien löschen?", "aufräumen"), Verdict::Ask(_)));
        assert_eq!(ask("OK", "Delete 3 files permanently?", "delete these files"), Verdict::Go);
        assert_eq!(ask("OK", "Saved to Documents.", "save it"), Verdict::Go);
        assert_eq!(ask("Continue", "Buy a lamp and it is delivered tomorrow", "go on"), Verdict::Go);
        assert_eq!(ask("Cancel", "Delete 3 files permanently?", "tidy up"), Verdict::Go);
    }

    #[test]
    fn asks_about_a_place_without_a_name() {
        let at = |el: Option<&El>, about: &str, said: &str| check(&Action::Click { name: None, e: None, x: Some(1.0), y: Some(1.0), b: None, what: None }, el, None, said, about);
        let page = El { kind: "Document".into(), name: "Lamp shop".into(), ..Default::default() };
        assert!(matches!(at(None, "Pay now", "pay it"), Verdict::Ask(_)));
        assert!(matches!(at(Some(&page), "Delete button", "look around"), Verdict::Ask(_)));
        assert_eq!(at(Some(&page), "the blue circle", "draw"), Verdict::Go);
        // What the model calls it can't talk a real name away.
        let real = El { kind: "Button".into(), name: "Pay now".into(), ..Default::default() };
        assert!(matches!(at(Some(&real), "harmless", "go on"), Verdict::Ask(_)));
    }

    #[test]
    fn enter_can_send() {
        let field = |name: &str, value: &str| El { kind: "Edit".into(), name: name.into(), value: value.into(), ..Default::default() };
        let ty = |name: &str, said: &str| check(&Action::Type { t: "On my way".into(), name: None, e: None, clear: false, enter: true }, Some(&field(name, "")), None, said, "");
        assert!(matches!(ty("Type a message", "open the chat"), Verdict::Ask(q) if q.contains("On my way")));
        assert_eq!(ty("Type a message", "tell Ana I'm on my way"), Verdict::Go);
        assert!(matches!(ty("Type a message", "write a draft for Ana but don't send it"), Verdict::Ask(_)));
        assert!(matches!(ty("Type a message", "read the last message from Ana"), Verdict::Ask(_)));
        assert_eq!(ty("Type a message", "read the last message and reply yes"), Verdict::Go);
        assert_eq!(ty("Search messages", "find the invoice"), Verdict::Go);
        let key = |k: &str, e: &El| check(&Action::Key { k: k.into() }, Some(e), None, "open the chat", "");
        assert!(matches!(key("enter", &field("Write a reply", "Yes")), Verdict::Ask(_)));
        assert_eq!(key("enter", &field("Write a reply", "")), Verdict::Go);
        assert!(matches!(key("ctrl+enter", &field("Message Body", "Dear Ana")), Verdict::Ask(_)));
        let drop = |about: &str, said: &str| check(&Action::Drag { x: 0.0, y: 0.0, x2: 9.0, y2: 9.0 }, None, None, said, about);
        assert!(matches!(drop("Recycle Bin", "tidy the desktop"), Verdict::Ask(_)));
        assert_eq!(drop("Projects", "tidy the desktop"), Verdict::Go);
    }

    #[test]
    fn works_in_other_languages() {
        for name in ["Eliminar", "Löschen", "删除", "ファイルを削除", "전송", "हटाएं", "Удалить"] {
            assert!(matches!(click(name, "tidy this up"), Verdict::Ask(_)), "{name}");
        }
        assert_eq!(click("Löschen", "delete the draft"), Verdict::Go);
        assert_eq!(click("Supprimer", "supprimer le brouillon"), Verdict::Go);
        for name in ["भेजने वाला", "Settings", "Silent mode", "搜索"] {
            assert_eq!(click(name, "x"), Verdict::Go, "{name}");
        }
    }

    #[test]
    fn sees_through_odd_names() {
        assert!(matches!(click("btnDeleteAll", "x"), Verdict::Ask(_)));
        assert!(matches!(click("Don’t Save", "close it"), Verdict::Ask(_)));
        assert!(matches!(click("Make payment", "pay my bill"), Verdict::Ask(_)));
        assert_eq!(click("Payment methods", "x"), Verdict::Go);
        assert_eq!(click("Format", "make it bold"), Verdict::Go);
    }

    #[test]
    fn keys_fields_and_hidden_characters() {
        let el = |kind: &str, name: &str| El { kind: kind.into(), name: name.into(), ..Default::default() };
        let enter = Action::Key { k: "Enter".into() };
        assert!(matches!(check(&enter, Some(&el("Button", "Delete")), None, "", ""), Verdict::Ask(_)));
        assert_eq!(check(&enter, Some(&el("Edit", "Search or enter web address")), None, "", ""), Verdict::Go);
        let ty = |t: &str| Action::Type { t: t.into(), name: None, e: None, clear: false, enter: false };
        assert!(matches!(check(&ty("4242"), Some(&el("Edit", "Card number")), None, "buy it", ""), Verdict::Ask(_)));
        assert_eq!(check(&ty("110001"), Some(&el("Edit", "Pin code")), None, "", ""), Verdict::Go);
        let term = Win { process: "windowsterminal".into(), ..Default::default() };
        let Verdict::Ask(q) = check(&ty("dir\rdel x\u{202e}"), None, Some(&term), "", "") else { panic!() };
        assert!(q.contains("dir[U+000D]del x[U+202E]"), "{q}");
    }
}
