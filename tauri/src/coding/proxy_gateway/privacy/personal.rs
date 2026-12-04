//! Opt-in personal-information rules.
//!
//! None of these rules are part of `PrivacyRules::default`; users enable each
//! category in the gateway UI. Every regex captures only the value that should
//! be replaced (or the full match when the whole match is the value), and the
//! filter functions reject shapes that are more likely to be identifiers,
//! sample data or code than personal data.

use chrono::{Datelike, Local};

use super::RuleFilter;

type BuiltinRule = (
    &'static str,
    &'static str,
    i32,
    Option<&'static str>,
    RuleFilter,
);

/// Rules for one builtin id. `None` means the id is unknown.
pub(super) fn builtin_rules(id: &str) -> Option<Vec<BuiltinRule>> {
    Some(match id {
        "phone" => vec![(PHONE_PATTERN, "PHONE", 52, None, RuleFilter::Phone)],
        "id_card" => vec![(ID_CARD_PATTERN, "ID_CARD", 66, None, RuleFilter::IdCard)],
        "bank_card" => vec![(
            BANK_CARD_PATTERN,
            "BANK_CARD",
            60,
            None,
            RuleFilter::BankCard,
        )],
        "ssn" => vec![
            (SSN_PATTERN, "SSN", 65, None, RuleFilter::Ssn),
            (
                SSN_LABELED_PATTERN,
                "SSN",
                65,
                Some("value"),
                RuleFilter::Ssn,
            ),
        ],
        "passport" => vec![
            (
                PASSPORT_EN_PATTERN,
                "PASSPORT",
                62,
                Some("value"),
                RuleFilter::Passport,
            ),
            (
                PASSPORT_CJK_PATTERN,
                "PASSPORT",
                62,
                Some("value"),
                RuleFilter::Passport,
            ),
        ],
        "iban" => vec![(IBAN_PATTERN, "IBAN", 64, Some("value"), RuleFilter::Iban)],
        "birthday" => vec![(
            BIRTHDAY_PATTERN,
            "BIRTHDAY",
            55,
            Some("value"),
            RuleFilter::Birthday,
        )],
        "mac" => vec![(MAC_PATTERN, "MAC", 54, None, RuleFilter::Mac)],
        "serial" => vec![
            (
                SERIAL_EN_PATTERN,
                "SERIAL",
                53,
                Some("value"),
                RuleFilter::Serial,
            ),
            (
                SERIAL_CJK_PATTERN,
                "SERIAL",
                53,
                Some("value"),
                RuleFilter::Serial,
            ),
        ],
        "username" => vec![
            (
                USERNAME_UNIX_PATTERN,
                "USERNAME",
                45,
                Some("value"),
                RuleFilter::Username,
            ),
            (
                USERNAME_WINDOWS_PATTERN,
                "USERNAME",
                45,
                Some("value"),
                RuleFilter::Username,
            ),
            (
                USERNAME_LINE_PATTERN,
                "USERNAME",
                45,
                Some("value"),
                RuleFilter::Username,
            ),
        ],
        "hostname" => vec![
            (
                HOSTNAME_LINE_PATTERN,
                "HOSTNAME",
                44,
                Some("value"),
                RuleFilter::Hostname,
            ),
            (
                HOSTNAME_SSH_PATTERN,
                "HOSTNAME",
                44,
                Some("value"),
                RuleFilter::Hostname,
            ),
        ],
        "bucket" => vec![
            (
                BUCKET_SCHEME_PATTERN,
                "BUCKET",
                43,
                Some("value"),
                RuleFilter::Bucket,
            ),
            (
                BUCKET_HOST_PATTERN,
                "BUCKET",
                43,
                Some("value"),
                RuleFilter::Bucket,
            ),
            (
                BUCKET_PATH_PATTERN,
                "BUCKET",
                43,
                Some("value"),
                RuleFilter::Bucket,
            ),
        ],
        _ => return None,
    })
}

/// Mainland China mobile numbers: 11 digits starting with `1[3-9]`, optionally
/// grouped 3-4-4 and optionally prefixed with `+86` or `86`.
const PHONE_PATTERN: &str = r"(?:\+?86[- ]?)?1[3-9][0-9](?:[- ]?[0-9]{4}){2}";

/// 18-digit PRC resident identity number: 17 digits and a digit or `X`.
const ID_CARD_PATTERN: &str =
    r"[1-9][0-9]{5}(?:18|19|20)[0-9]{2}(?:0[1-9]|1[0-2])(?:0[1-9]|[12][0-9]|3[01])[0-9]{3}[0-9Xx]";

/// 16-19 digit bank card number, optionally grouped in fours.
const BANK_CARD_PATTERN: &str = r"[1-9][0-9]{3}(?:[ -]?[0-9]{4}){3}(?:[ -]?[0-9]{1,3})?";

/// US Social Security number written as `123-45-6789`.
const SSN_PATTERN: &str = r"[0-9]{3}-[0-9]{2}-[0-9]{4}";

/// The same number after `SSN` or `social security number`, compact or spaced.
const SSN_LABELED_PATTERN: &str = r#"(?i:\bssn\b|\bsocial[ \t]+security(?:[ \t]+(?:number|no\.?|#))?)[ \t]*(?:[:#=：][ \t]*)?(?:(?i:is)[ \t]+)?["']?(?P<value>[0-9]{3}[ -][0-9]{2}[ -][0-9]{4}|[0-9]{9})"#;

/// `passport`, `passport no.` and similar labels followed by a 6-9 character
/// value.
const PASSPORT_EN_PATTERN: &str = r#"(?i:\bpassport\b(?:[ \t]*(?:no\.?|number|num|#))?)[ \t]*(?:[:#=：][ \t]*)?(?:(?i:is|was)[ \t]+)?["']?(?P<value>[A-Za-z0-9]{6,9})"#;

/// Chinese and Japanese passport labels.
const PASSPORT_CJK_PATTERN: &str = r#"(?:护照(?:号码|号)?|護照(?:號碼|号码|番号)?|パスポート(?:番号)?)[ \t]*(?:[:：=][ \t]*)?(?:是[ \t]*|は[ \t]*)?["']?(?P<value>[A-Za-z0-9]{6,9})"#;

/// Two country letters, two check digits and 11-30 alphanumeric characters,
/// either compact or printed in groups of four. The boundary is outside the
/// capture so an IBAN directly after CJK text is still found.
const IBAN_PATTERN: &str = r"(?:^|[^A-Za-z0-9])(?P<value>[A-Z]{2}[0-9]{2}(?:[A-Z0-9]{11,30}|(?: [A-Z0-9]{4}){2,7}(?: [A-Z0-9]{1,3})?))(?:[^A-Za-z0-9]|$)";

/// A birthday label followed by a numeric date.
const BIRTHDAY_PATTERN: &str = r#"(?:(?i:\bdate[ \t]+of[ \t]+birth|\bbirth[ \t_-]?date|\bbirthday|\bdob\b|\bd\.o\.b\.?|\bborn(?:[ \t]+on)?)|出生年月日|出生日期|出生於|出生于|生日|誕生日|生年月日)["']?[ \t]*(?:[:#=：][ \t]*)?(?:(?i:is|was)[ \t]+|是[ \t]*|为[ \t]*|為[ \t]*|は[ \t]*)?["']?(?P<value>[0-9]{4}[-/.][0-9]{1,2}[-/.][0-9]{1,2}|[0-9]{4}[ \t]*年[ \t]*[0-9]{1,2}[ \t]*月[ \t]*[0-9]{1,2}[ \t]*日?|[0-9]{1,2}[-/.][0-9]{1,2}[-/.][0-9]{4})"#;

/// Six hexadecimal pairs separated by `:` or `-`.
const MAC_PATTERN: &str =
    r"(?:[0-9A-Fa-f]{2}(?::[0-9A-Fa-f]{2}){5}|[0-9A-Fa-f]{2}(?:-[0-9A-Fa-f]{2}){5})";

/// `S/N`, `Serial`, `Serial No.`, `SN` and a separator, then 5-40 characters.
const SERIAL_EN_PATTERN: &str = r#"(?i:\bserial[ \t_-]?(?:number|num|no\.?|#)?|\bs/n|\bsn)(?:[ \t]*\([^)\n]{1,20}\))?["']?[ \t]*[:#=：][ \t]*["']?(?P<value>[A-Za-z0-9][A-Za-z0-9-]{4,39})"#;

/// Chinese, Japanese and German serial labels with an optional separator.
const SERIAL_CJK_PATTERN: &str = r#"(?:序列号|序列號|シリアル番号|(?i:seriennummer))[ \t]*(?:[:：=][ \t]*)?(?:是[ \t]*)?["']?(?P<value>[A-Za-z0-9][A-Za-z0-9-]{4,39})"#;

/// `/Users/<name>` and `/home/<name>`.
const USERNAME_UNIX_PATTERN: &str =
    r#"(?:/Users|/home)/(?P<value>[^\s/\\:*?"'<>|,;()\[\]{}$%`]{1,64})"#;

/// `C:\Users\<name>`, `C:\Documents and Settings\<name>` and slash variants.
const USERNAME_WINDOWS_PATTERN: &str = r#"(?i)[A-Za-z]:[\\/]{1,4}(?:Users|Documents and Settings)[\\/]{1,4}(?P<value>[^\\/:*?"'<>|,;()\[\]{}$%`]+)"#;

/// A line that assigns a login name.
const USERNAME_LINE_PATTERN: &str = r#"(?m)^[ \t]*["']?(?i:user(?:[ \t_-]?name)?|login(?:[ \t_-]?name)?|logname|用户名|用戶名|ユーザー名)["']?[ \t]*[:=：][ \t]*["']?(?P<value>[A-Za-z0-9_][A-Za-z0-9._-]{0,31})["']?[ \t]*[,;]?[ \t]*$"#;

/// A line that assigns a hostname.
const HOSTNAME_LINE_PATTERN: &str = r#"(?im)^[ \t]*["']?(?:host[ \t_-]?name|computer[ \t_-]?name|machine[ \t_-]?name|device[ \t_-]?name|主机名|主機名|計算機名|コンピュータ名|コンピューター名)["']?[ \t]*[:=：][ \t]*["']?(?P<value>[A-Za-z0-9][A-Za-z0-9-]{0,62}(?:\.[A-Za-z0-9-]{1,63})*)["']?[ \t]*[,;]?[ \t]*$"#;

/// SSH config's indented `HostName x` line.
const HOSTNAME_SSH_PATTERN: &str = r"(?im)^[ \t]+HostName[ \t]+(?P<value>[A-Za-z0-9][A-Za-z0-9-]{0,62}(?:\.[A-Za-z0-9-]{1,63})*)[ \t]*$";

/// A bucket name after a storage scheme. The boundary is outside the capture
/// so a scheme directly after CJK text is still found.
const BUCKET_SCHEME_PATTERN: &str = r"(?i:(?:^|[^A-Za-z0-9])(?:s3a?|s3n|gs|oss|cosn?|obs|r2|ks3|bos|tos)://)(?P<value>[A-Za-z0-9](?:[A-Za-z0-9._-]{0,61}[A-Za-z0-9])?)";

/// A bucket name in a virtual-hosted storage URL.
const BUCKET_HOST_PATTERN: &str = r"(?i)(?:^|[^A-Za-z0-9.-])(?P<value>[a-z0-9](?:[a-z0-9.-]{0,61}[a-z0-9])?)\.(?:s3(?:[.-](?:dualstack\.)?[a-z0-9-]+)?\.amazonaws\.com(?:\.cn)?|s3-accelerate\.amazonaws\.com|storage\.googleapis\.com|oss-[a-z0-9-]+\.aliyuncs\.com|cos\.[a-z0-9-]+\.myqcloud\.com|obs\.[a-z0-9-]+\.myhuaweicloud\.com|r2\.cloudflarestorage\.com|tos-[a-z0-9-]+\.volces\.com)";

/// A bucket name in a path-style storage URL: `s3.amazonaws.com/<bucket>`.
const BUCKET_PATH_PATTERN: &str = r"(?i:(?:^|[^A-Za-z0-9.-])(?:s3(?:[.-](?:dualstack\.)?[a-z0-9-]+)?\.amazonaws\.com(?:\.cn)?|s3-accelerate\.amazonaws\.com|storage\.googleapis\.com|storage\.cloud\.google\.com|oss-[a-z0-9-]+\.aliyuncs\.com|cos\.[a-z0-9-]+\.myqcloud\.com|obs\.[a-z0-9-]+\.myhuaweicloud\.com|tos-[a-z0-9-]+\.volces\.com)/(?P<value>[A-Za-z0-9](?:[A-Za-z0-9._-]{0,61}[A-Za-z0-9])?))";

const PHONE_WORDS: &[&str] = &[
    "phone",
    "phones",
    "mobile",
    "mobiles",
    "tel",
    "telephone",
    "cell",
    "cellphone",
    "contact",
    "contacts",
    "whatsapp",
    "sms",
    "msisdn",
    "fax",
];

const PHONE_MARKS: &[&str] = &["手机", "手机号", "電話", "电话", "联系", "聯繫", "联络"];

/// Words that make a preceding number an identifier rather than a phone.
const ID_WORDS: &[&str] = &[
    "order",
    "id",
    "uid",
    "no",
    "number",
    "ticket",
    "invoice",
    "trace",
    "span",
    "req",
    "request",
    "build",
    "run",
    "job",
    "task",
    "commit",
    "session",
    "inode",
    "offset",
    "seq",
    "pid",
    "tweet",
    "item",
    "sku",
    "tx",
    "txn",
    "block",
    "isbn",
    "nonce",
    "seed",
    "订单",
    "订单号",
    "单号",
    "编号",
    "流水号",
    "工单",
    "工单号",
    "运单号",
    "快递单号",
    "订单编号",
    "交易号",
    "序号",
    "账单号",
    "id号",
    "批次号",
    "批号",
];

const COUNT_UNITS_ASCII: &[&str] = &[
    "b",
    "byte",
    "bytes",
    "bit",
    "bits",
    "kb",
    "kib",
    "mb",
    "mib",
    "gb",
    "gib",
    "tb",
    "tib",
    "ns",
    "ns/op",
    "us",
    "µs",
    "ms",
    "s",
    "sec",
    "secs",
    "second",
    "seconds",
    "min",
    "mins",
    "minute",
    "minutes",
    "hour",
    "hours",
    "hrs",
    "token",
    "tokens",
    "row",
    "rows",
    "line",
    "lines",
    "item",
    "items",
    "record",
    "records",
    "entries",
    "ops",
    "allocs/op",
];

const COUNT_UNITS_CJK: &[&str] = &[
    "条", "個", "个", "次", "元", "字节", "字節", "毫秒", "纳秒", "納秒", "微秒", "秒", "行", "笔",
    "筆", "万", "萬", "亿", "億",
];

const NOT_NAMES: &[&str] = &[
    "shared",
    "public",
    "guest",
    "default",
    "default user",
    "all users",
    "user",
    "username",
    "user_name",
    "yourname",
    "your-name",
    "your_name",
    "yourusername",
    "you",
    "me",
    "name",
    "example",
    "foo",
    "bar",
    "someone",
    "john",
    "jdoe",
    "runner",
    "node",
    "vscode",
    "codespace",
    "linuxbrew",
    "...",
];

const NOT_USERS: &[&str] = &[
    "git",
    "root",
    "ec2-user",
    "ubuntu",
    "admin",
    "postgres",
    "www-data",
    "nobody",
    "centos",
    "debian",
    "fedora",
    "azureuser",
    "opc",
    "core",
    "vagrant",
    "docker",
    "str",
    "string",
    "int",
    "bool",
    "any",
    "none",
    "null",
    "nil",
    "true",
    "false",
    "undefined",
    "hi",
    "hello",
    "hey",
    "yes",
    "no",
    "ok",
    "okay",
    "thanks",
    "continue",
    "go",
    "stop",
    "help",
    "test",
    "y",
    "n",
];

const CODE_OBJECTS: &[&str] = &[
    "self", "this", "os", "process", "request", "req", "ctx", "context", "config", "cfg", "conf",
    "settings", "env", "args", "opts", "options", "props", "params", "session", "socket",
    "platform", "window", "location", "url", "u", "r", "c", "s", "m", "p", "x", "data", "info",
    "user",
];

const PUBLIC_HOSTS: &[&str] = &[
    "github.com",
    "gitlab.com",
    "bitbucket.org",
    "ssh.dev.azure.com",
    "vs-ssh.visualstudio.com",
    "localhost",
    "host",
    "hostname",
    "server",
    "remote",
    "example",
    "your-server",
    "str",
    "string",
    "none",
    "null",
    "true",
    "false",
    "undefined",
];

const NOT_BUCKETS: &[&str] = &[
    "bucket",
    "my-bucket",
    "mybucket",
    "bucket-name",
    "bucketname",
    "my-bucket-name",
    "your-bucket",
    "your-bucket-name",
    "yourbucket",
    "example-bucket",
    "examplebucket",
    "amzn-s3-demo-bucket",
    "doc-example-bucket",
    "s3",
    "www",
    "storage",
    "container",
    "mycontainer",
    "my-container",
    "mystorageaccount",
    "account",
    "upload",
    "download",
    "batch",
    "b",
    "v1",
    "v2",
    "api",
];

/// ISO 13616 IBAN lengths, one entry per country code.
const IBAN_LENGTHS: &[(&str, usize)] = &[
    ("AD", 24),
    ("AE", 23),
    ("AL", 28),
    ("AT", 20),
    ("AZ", 28),
    ("BA", 20),
    ("BE", 16),
    ("BG", 22),
    ("BH", 22),
    ("BI", 27),
    ("BR", 29),
    ("BY", 28),
    ("CH", 21),
    ("CR", 22),
    ("CY", 28),
    ("CZ", 24),
    ("DE", 22),
    ("DJ", 27),
    ("DK", 18),
    ("DO", 28),
    ("EE", 20),
    ("EG", 29),
    ("ES", 24),
    ("FI", 18),
    ("FK", 18),
    ("FO", 18),
    ("FR", 27),
    ("GB", 22),
    ("GE", 22),
    ("GI", 23),
    ("GL", 18),
    ("GR", 27),
    ("GT", 28),
    ("HN", 28),
    ("HR", 21),
    ("HU", 28),
    ("IE", 22),
    ("IL", 23),
    ("IQ", 23),
    ("IS", 26),
    ("IT", 27),
    ("JO", 30),
    ("KW", 30),
    ("KZ", 20),
    ("LB", 28),
    ("LC", 32),
    ("LI", 21),
    ("LT", 20),
    ("LU", 20),
    ("LV", 21),
    ("LY", 25),
    ("MC", 27),
    ("MD", 24),
    ("ME", 22),
    ("MK", 19),
    ("MN", 20),
    ("MR", 27),
    ("MT", 31),
    ("MU", 30),
    ("NI", 28),
    ("NL", 18),
    ("NO", 15),
    ("OM", 23),
    ("PK", 24),
    ("PL", 28),
    ("PS", 29),
    ("PT", 25),
    ("QA", 29),
    ("RO", 24),
    ("RS", 22),
    ("RU", 33),
    ("SA", 24),
    ("SC", 31),
    ("SD", 18),
    ("SE", 24),
    ("SI", 19),
    ("SK", 24),
    ("SM", 27),
    ("SO", 23),
    ("ST", 25),
    ("SV", 28),
    ("TL", 23),
    ("TN", 24),
    ("TR", 26),
    ("UA", 29),
    ("VA", 22),
    ("VG", 24),
    ("XK", 20),
    ("YE", 30),
];

pub(super) fn phone_value_is_real(text: &str, start: usize, end: usize) -> bool {
    let bytes = text.as_bytes();
    let word_byte = |byte: u8| byte.is_ascii_alphanumeric() || byte == b'_';
    if start > 0 && word_byte(bytes[start - 1]) {
        return false;
    }
    if bytes.get(end).is_some_and(|byte| word_byte(*byte)) {
        return false;
    }
    let value = &text[start..end];
    let mut digits = String::new();
    let mut has_plus = false;
    for (index, character) in value.char_indices() {
        match character {
            '+' if index == 0 => has_plus = true,
            '0'..='9' => digits.push(character),
            '-' | ' ' | '\t' => {}
            _ => return false,
        }
    }
    let explicit_prefix = has_plus || (digits.len() == 13 && digits.starts_with("86"));
    let core = if digits.len() == 13 && digits.starts_with("86") {
        &digits[2..]
    } else {
        digits.as_str()
    };
    if core.len() != 11
        || !core.starts_with('1')
        || !matches!(core.as_bytes()[1], b'3'..=b'9')
        || !core.bytes().all(|byte| byte.is_ascii_digit())
    {
        return false;
    }
    if let Some(name) = field_name_before(text, start) {
        if phone_name(&name) {
            return true;
        }
        if field_name_words(&name)
            .iter()
            .any(|word| list_contains(ID_WORDS, word))
        {
            return false;
        }
    }
    if id_word_before(text, start) {
        return false;
    }
    if explicit_prefix {
        return true;
    }
    if count_unit_after(text, end) {
        return false;
    }
    if let Some(segment) = path_segment_before(text, start) {
        if segment.bytes().any(|byte| byte.is_ascii_alphabetic()) {
            return phone_name(segment);
        }
    }
    true
}

pub(super) fn id_card_value_is_real(text: &str, start: usize, end: usize) -> bool {
    let bytes = text.as_bytes();
    let word_byte = |byte: u8| byte.is_ascii_alphanumeric() || byte == b'_';
    if start > 0 && word_byte(bytes[start - 1]) {
        return false;
    }
    if bytes.get(end).is_some_and(|byte| word_byte(*byte)) {
        return false;
    }
    let value = text[start..end].to_ascii_uppercase();
    let value_bytes = value.as_bytes();
    if value_bytes.len() != 18 || !value_bytes[..17].iter().all(u8::is_ascii_digit) {
        return false;
    }
    let year = decimal(&value_bytes[6..10]);
    let month = decimal(&value_bytes[10..12]);
    let day = decimal(&value_bytes[12..14]);
    if !valid_date(year, month, day) {
        return false;
    }
    const WEIGHTS: [u32; 17] = [7, 9, 10, 5, 8, 4, 2, 1, 6, 3, 7, 9, 10, 5, 8, 4, 2];
    let sum = (0..17)
        .map(|index| (value_bytes[index] - b'0') as u32 * WEIGHTS[index])
        .sum::<u32>();
    const CHECKSUM: &[u8; 11] = b"10X98765432";
    if value_bytes[17] != CHECKSUM[(sum % 11) as usize] {
        return false;
    }
    !all_characters_equal(&value)
}

pub(super) fn bank_card_value_is_real(text: &str, start: usize, end: usize) -> bool {
    let bytes = text.as_bytes();
    let word_byte = |byte: u8| byte.is_ascii_alphanumeric() || byte == b'_';
    if start > 0 && word_byte(bytes[start - 1]) {
        return false;
    }
    if bytes.get(end).is_some_and(|byte| word_byte(*byte)) {
        return false;
    }
    let mut digits = String::new();
    for character in text[start..end].chars() {
        match character {
            '0'..='9' => digits.push(character),
            '-' | ' ' => {}
            _ => return false,
        }
    }
    if !(16..=19).contains(&digits.len()) || digits.starts_with('0') {
        return false;
    }
    luhn_ok(&digits) && !all_characters_equal(&digits)
}

pub(super) fn ssn_value_is_real(text: &str, start: usize, end: usize) -> bool {
    let bytes = text.as_bytes();
    let word_byte = |byte: u8| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-';
    if start > 0 && word_byte(bytes[start - 1]) {
        return false;
    }
    if bytes.get(end).is_some_and(|byte| word_byte(*byte)) {
        return false;
    }
    let mut digits = String::new();
    for character in text[start..end].chars() {
        match character {
            '0'..='9' => digits.push(character),
            '-' | ' ' => {}
            _ => return false,
        }
    }
    if digits.len() != 9 {
        return false;
    }
    let area = &digits[..3];
    let group = &digits[3..5];
    let serial = &digits[5..];
    if area == "000" || area == "666" || area.starts_with('9') || group == "00" || serial == "0000"
    {
        return false;
    }
    if matches!(digits.as_str(), "123456789" | "078051120" | "219099999") {
        return false;
    }
    !all_characters_equal(&digits)
}

pub(super) fn passport_value_is_real(text: &str, start: usize, end: usize) -> bool {
    let bytes = text.as_bytes();
    if start > 0 && (bytes[start - 1].is_ascii_alphanumeric() || bytes[start - 1] == b'_') {
        return false;
    }
    if bytes
        .get(end)
        .is_some_and(|byte| byte.is_ascii_alphanumeric() || *byte == b'_')
    {
        return false;
    }
    let value = &text[start..end];
    if !(6..=9).contains(&value.len()) || !value.bytes().all(|byte| byte.is_ascii_alphanumeric()) {
        return false;
    }
    let digits = value.bytes().filter(u8::is_ascii_digit).count();
    digits >= 5 && !all_characters_equal(value)
}

pub(super) fn iban_value_is_real(text: &str, start: usize, end: usize) -> bool {
    let bytes = text.as_bytes();
    if start > 0 && bytes[start - 1].is_ascii_alphanumeric() {
        return false;
    }
    if bytes.get(end).is_some_and(u8::is_ascii_alphanumeric) {
        return false;
    }
    let compact = text[start..end]
        .chars()
        .filter(|character| *character != ' ')
        .collect::<String>();
    if compact.len() < 15 || compact.len() > 34 {
        return false;
    }
    let compact_bytes = compact.as_bytes();
    if !compact_bytes[..2].iter().all(u8::is_ascii_uppercase)
        || !compact_bytes[2..4].iter().all(u8::is_ascii_digit)
        || !compact_bytes.iter().all(u8::is_ascii_alphanumeric)
    {
        return false;
    }
    let country = &compact[..2];
    let Some(expected_len) = iban_length(country) else {
        return false;
    };
    if compact.len() != expected_len {
        return false;
    }
    let rearranged = format!("{}{}", &compact[4..], &compact[..4]);
    let mut remainder = 0u32;
    for byte in rearranged.bytes() {
        match byte {
            b'0'..=b'9' => remainder = (remainder * 10 + (byte - b'0') as u32) % 97,
            b'A'..=b'Z' => remainder = (remainder * 100 + (byte - b'A') as u32 + 10) % 97,
            _ => return false,
        }
    }
    remainder == 1
}

pub(super) fn birthday_value_is_real(value: &str) -> bool {
    let mut runs: Vec<(u32, usize)> = Vec::new();
    let mut current = String::new();
    for character in value.chars() {
        if character.is_ascii_digit() {
            current.push(character);
        } else if matches!(character, '-' | '/' | '.' | ' ' | '年' | '月' | '日') {
            if !current.is_empty() {
                runs.push((current.parse().unwrap_or(0), current.len()));
                current.clear();
            }
        } else {
            return false;
        }
    }
    if !current.is_empty() {
        runs.push((current.parse().unwrap_or(0), current.len()));
    }
    let date = if runs.len() == 3 && runs[0].1 == 4 {
        (runs[0].0, runs[1].0, runs[2].0)
    } else if runs.len() == 3 && runs[2].1 == 4 {
        let (first, second, year) = (runs[0].0, runs[1].0, runs[2].0);
        if valid_date(year, first, second) {
            (year, first, second)
        } else if valid_date(year, second, first) {
            (year, second, first)
        } else {
            return false;
        }
    } else {
        return false;
    };
    let (year, month, day) = date;
    valid_date(year, month, day) && older_than_one_year(year, month, day)
}

pub(super) fn mac_value_is_real(text: &str, start: usize, end: usize) -> bool {
    let bytes = text.as_bytes();
    let boundary = |byte: u8| byte.is_ascii_hexdigit() || byte == b':' || byte == b'-';
    if start > 0 && boundary(bytes[start - 1]) {
        return false;
    }
    if bytes.get(end).is_some_and(|byte| boundary(*byte)) {
        return false;
    }
    let normalized = text[start..end].replace('-', ":").to_ascii_lowercase();
    if matches!(
        normalized.as_str(),
        "00:00:00:00:00:00"
            | "ff:ff:ff:ff:ff:ff"
            | "00:11:22:33:44:55"
            | "aa:bb:cc:dd:ee:ff"
            | "01:23:45:67:89:ab"
            | "12:34:56:78:9a:bc"
    ) {
        return false;
    }
    let mut parts = normalized.split(':');
    let Some(first) = parts.next() else {
        return false;
    };
    if parts.all(|part| part == first) {
        return false;
    }
    normalized.bytes().any(|byte| matches!(byte, b'a'..=b'f'))
}

pub(super) fn serial_value_is_real(value: &str) -> bool {
    value.len() >= 6
        && value.bytes().any(|byte| byte.is_ascii_digit())
        && !all_characters_equal(value)
}

pub(super) fn username_value_is_real(text: &str, start: usize, end: usize) -> bool {
    let value = &text[start..end];
    if value.is_empty()
        || value.starts_with('.')
        || value.contains('$')
        || value.contains('%')
        || value.contains('<')
        || value.contains('>')
        || value.contains('{')
        || value.contains('}')
    {
        return false;
    }
    let lower = value.to_ascii_lowercase();
    if list_contains(NOT_NAMES, &lower) {
        return false;
    }
    let before = &text[..start];
    let lower_before = before.to_ascii_lowercase();
    let path_context = lower_before.ends_with("/users/")
        || lower_before.ends_with("/home/")
        || lower_before.ends_with("\\users\\")
        || lower_before.ends_with("\\documents and settings\\");
    if path_context {
        return true;
    }
    if list_contains(NOT_USERS, &lower) {
        return false;
    }
    !value_looks_like_code(value)
}

pub(super) fn hostname_value_is_real(value: &str) -> bool {
    let lower = value.trim_end_matches('.').to_ascii_lowercase();
    if lower.len() < 2 || list_contains(PUBLIC_HOSTS, &lower) {
        return false;
    }
    if ["process.", "os.", "env.", "request.", "self.", "config."]
        .iter()
        .any(|prefix| lower.starts_with(prefix))
    {
        return false;
    }
    if is_ip_address(&lower) {
        return false;
    }
    if matches!(
        lower.as_str(),
        "example.com" | "example.org" | "example.net"
    ) {
        return false;
    }
    ![
        ".example.com",
        ".example.org",
        ".example.net",
        ".example",
        ".test",
        ".invalid",
        ".localhost",
    ]
    .iter()
    .any(|suffix| lower.ends_with(suffix))
}

pub(super) fn bucket_value_is_real(value: &str) -> bool {
    let lower = value.to_ascii_lowercase();
    lower.len() >= 3
        && !lower.bytes().all(|byte| byte.is_ascii_digit())
        && !list_contains(NOT_BUCKETS, &lower)
}

/// The field name immediately before a value, allowing whitespace, quotes,
/// backslashes and a `:`/`=`/`：`/`>` separator between the name and the value.
fn field_name_before(text: &str, value_start: usize) -> Option<String> {
    let prefix = text.get(..value_start)?;
    let mut index = prefix.len();
    while let Some((position, character)) = prefix[..index].char_indices().next_back() {
        if matches!(character, ' ' | '\t' | '"' | '\'' | '`' | '\\') {
            index = position;
        } else {
            break;
        }
    }
    let separator = prefix[..index].chars().next_back()?;
    if !matches!(separator, ':' | '=' | '：' | '>') {
        return None;
    }
    index -= separator.len_utf8();
    while let Some((position, character)) = prefix[..index].char_indices().next_back() {
        if matches!(character, ' ' | '\t' | '"' | '\'' | '`' | '\\') {
            index = position;
        } else {
            break;
        }
    }
    let mut begin = index;
    while let Some((position, character)) = prefix[..begin].char_indices().next_back() {
        let is_name = character.is_ascii_alphanumeric()
            || matches!(character, '_' | '.' | '-')
            || ('\u{4e00}'..='\u{9fff}').contains(&character);
        if is_name {
            begin = position;
        } else {
            break;
        }
    }
    if begin == index {
        return None;
    }
    Some(prefix[begin..index].to_string())
}

/// Split a field name into lowercase words on `_`, `.`, `-` and camelCase
/// boundaries, so `order_id`, `orderId` and `order-id` all yield `order`/`id`.
fn field_name_words(name: &str) -> Vec<String> {
    let mut words = Vec::new();
    for part in name.split(|character| matches!(character, '_' | '.' | '-')) {
        let mut current = String::new();
        let mut previous_was_lower = false;
        for character in part.chars() {
            if character.is_ascii_uppercase() && previous_was_lower && !current.is_empty() {
                words.push(current.to_ascii_lowercase());
                current.clear();
            }
            current.push(character);
            previous_was_lower = character.is_ascii_lowercase() || character.is_ascii_digit();
        }
        if !current.is_empty() {
            words.push(current.to_ascii_lowercase());
        }
    }
    words
}

fn phone_name(name: &str) -> bool {
    if PHONE_MARKS.iter().any(|mark| name.contains(mark)) {
        return true;
    }
    field_name_words(name)
        .iter()
        .any(|word| list_contains(PHONE_WORDS, word))
}

fn id_word_before(text: &str, value_start: usize) -> bool {
    let before = &text[..value_start];
    if before.ends_with('#') {
        return true;
    }
    if let Some(name) = field_name_before(text, value_start) {
        if field_name_words(&name)
            .iter()
            .any(|word| list_contains(ID_WORDS, word))
        {
            return true;
        }
    }
    let mut tail_start = before.len().saturating_sub(64);
    while tail_start < before.len() && !before.is_char_boundary(tail_start) {
        tail_start += 1;
    }
    let mut tail = before[tail_start..].trim_end_matches(|character: char| {
        character.is_whitespace()
            || matches!(
                character,
                '"' | '\''
                    | '“'
                    | '”'
                    | '「'
                    | '」'
                    | '('
                    | '['
                    | '{'
                    | ','
                    | ';'
                    | '_'
                    | '-'
                    | '.'
            )
    });
    for copula in ["是", "为", "為"] {
        if let Some(stripped) = tail.strip_suffix(copula) {
            tail = stripped.trim_end();
        }
    }
    if tail.ends_with('#') {
        return true;
    }
    // A field-like token without a `:`/`=` separator still names the value:
    // `order_id 139…`, `orderId 139…`. Split it the same way as a field name,
    // but a phone word (`phone_number`) wins as before.
    let token_start = tail
        .char_indices()
        .rev()
        .find(|(_, character)| {
            !(character.is_ascii_alphanumeric() || matches!(character, '_' | '.' | '-'))
        })
        .map(|(position, character)| position + character.len_utf8())
        .unwrap_or(0);
    let token = &tail[token_start..];
    if !token.is_empty() {
        let words = field_name_words(token);
        if words.len() > 1
            && words.iter().any(|word| list_contains(ID_WORDS, word))
            && !phone_name(token)
        {
            return true;
        }
    }
    for word in ID_WORDS {
        let Some(head) = tail.strip_suffix(word) else {
            continue;
        };
        if word
            .chars()
            .next()
            .is_some_and(|character| character.is_ascii_alphanumeric())
        {
            let previous = head.chars().next_back();
            if previous
                .is_some_and(|character| character.is_ascii_alphanumeric() || character == '_')
            {
                continue;
            }
        }
        if matches!(*word, "no" | "number") {
            let head = head.trim_end_matches(|character: char| {
                character.is_whitespace() || matches!(character, '"' | '\'' | '“' | '(')
            });
            let previous_word = field_name_words(head).pop().unwrap_or_default();
            if phone_name(&previous_word) || PHONE_MARKS.iter().any(|mark| head.ends_with(mark)) {
                continue;
            }
        }
        return true;
    }
    false
}

fn count_unit_after(text: &str, end: usize) -> bool {
    let rest = &text[end..];
    if rest.starts_with('%') {
        return true;
    }
    let rest = rest.trim_start_matches([' ', '\t']);
    if COUNT_UNITS_CJK.iter().any(|unit| rest.starts_with(unit)) {
        return true;
    }
    // Read the next ASCII word (units may contain `/` and `µ`).
    let mut length = 0;
    for character in rest.chars() {
        if character.is_ascii_alphabetic() || character == '/' || character == 'µ' {
            length += character.len_utf8();
            if length > 12 {
                return false;
            }
        } else {
            break;
        }
    }
    if length == 0 {
        return false;
    }
    let word = rest[..length].to_ascii_lowercase();
    list_contains(COUNT_UNITS_ASCII, word.trim_end_matches('/'))
}

fn path_segment_before<'a>(text: &'a str, value_start: usize) -> Option<&'a str> {
    if value_start == 0 || text.as_bytes()[value_start - 1] != b'/' {
        return None;
    }
    let prefix = &text[..value_start - 1];
    let mut begin = prefix.len();
    for (position, character) in prefix.char_indices().rev() {
        if character.is_whitespace()
            || matches!(
                character,
                '/' | '"' | '\'' | '(' | '<' | '[' | '=' | '?' | '&' | ',' | ';'
            )
        {
            break;
        }
        begin = position;
    }
    Some(&prefix[begin..])
}

fn luhn_ok(digits: &str) -> bool {
    let mut sum = 0u32;
    for (index, byte) in digits.bytes().rev().enumerate() {
        let mut digit = (byte - b'0') as u32;
        if index % 2 == 1 {
            digit *= 2;
            if digit > 9 {
                digit -= 9;
            }
        }
        sum += digit;
    }
    sum % 10 == 0
}

fn iban_length(country: &str) -> Option<usize> {
    IBAN_LENGTHS
        .iter()
        .find(|(code, _)| *code == country)
        .map(|(_, length)| *length)
}

fn valid_date(year: u32, month: u32, day: u32) -> bool {
    if !(1900..=2099).contains(&year) || !(1..=12).contains(&month) || day == 0 {
        return false;
    }
    let days = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap_year(year) => 29,
        2 => 28,
        _ => return false,
    };
    day <= days
}

fn is_leap_year(year: u32) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

fn older_than_one_year(year: u32, month: u32, day: u32) -> bool {
    let today = Local::now().date_naive();
    let previous_year = (today.year() as u32).saturating_sub(1);
    if year < previous_year {
        return true;
    }
    if year > previous_year {
        return false;
    }
    (month, day) < (today.month(), today.day())
}

fn decimal(bytes: &[u8]) -> u32 {
    bytes
        .iter()
        .fold(0, |value, byte| value * 10 + (byte - b'0') as u32)
}

fn all_characters_equal(value: &str) -> bool {
    let mut characters = value.chars();
    let Some(first) = characters.next() else {
        return true;
    };
    characters.all(|character| character == first)
}

fn value_looks_like_code(value: &str) -> bool {
    let lower = value.to_ascii_lowercase();
    if let Some((first, _)) = lower.split_once('.') {
        if list_contains(CODE_OBJECTS, first) {
            return true;
        }
    }
    let last = lower.rsplit('.').next().unwrap_or_default();
    list_contains(NOT_USERS, last)
        || list_contains(NOT_NAMES, last)
        || list_contains(PUBLIC_HOSTS, last)
}

fn is_ip_address(value: &str) -> bool {
    if value.contains(':')
        && value
            .chars()
            .all(|character| character.is_ascii_hexdigit() || character == ':' || character == '.')
    {
        return true;
    }
    let parts = value.split('.').collect::<Vec<_>>();
    parts.len() == 4
        && parts.iter().all(|part| {
            !part.is_empty()
                && part.len() <= 3
                && part.bytes().all(|byte| byte.is_ascii_digit())
                && part.parse::<u16>().is_ok_and(|number| number <= 255)
        })
}

fn list_contains(list: &[&str], value: &str) -> bool {
    list.iter().any(|entry| *entry == value)
}
