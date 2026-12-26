//! Characters to tokens.
use alloc::string::String;
use alloc::vec::Vec;
use crate::Trouble;
#[derive(Debug, Clone, PartialEq)]
pub enum Token {
    Number(f64), Str(String), Name(String),
    Var, Let, Const, Function, Return, If, Else, While, For,
    True, False, Null, Undefined, Break, Continue,
    Assign, Equal, NotEqual, Less, LessOrEqual, Greater, GreaterOrEqual,
    Plus, Minus, Star, Slash, Percent, LogicalOr, LogicalAnd, Not,
    OpenParen, CloseParen, OpenBrace, CloseBrace, OpenBracket, CloseBracket,
    Comma, Dot, Semicolon, Colon, Arrow, End,
}
#[derive(Debug, Clone, PartialEq)]
pub struct Spanned { pub token: Token, pub line: usize }
pub fn lex(source: &str) -> Result<Vec<Spanned>, Trouble> {
    let chars: Vec<char> = source.chars().collect();
    let mut out = Vec::new(); let mut at = 0usize; let mut line = 1usize;
    while at < chars.len() {
        let c = chars[at];
        if c=='\n' { at+=1; line+=1; continue; }
        if c==' '||c=='\t'||c=='\r' { at+=1; continue; }
        if c=='/'&&at+1<chars.len()&&chars[at+1]=='/' { while at<chars.len()&&chars[at]!='\n' { at+=1; } continue; }
        if c=='/'&&at+1<chars.len()&&chars[at+1]=='*' { at+=2; let mut closed=false;
            while at<chars.len() { if chars[at]=='*'&&at+1<chars.len()&&chars[at+1]=='/' { at+=2; closed=true; break; } if chars[at]=='\n' { line+=1; } at+=1; }
            if !closed { return Err(Trouble::at(line,"this comment never ends")); } continue; }
        if c.is_ascii_digit()||(c=='.'&&at+1<chars.len()&&chars[at+1].is_ascii_digit()) {
            let from=at;
            while at<chars.len()&&chars[at].is_ascii_digit() { at+=1; }
            if at<chars.len()&&chars[at]=='.' { at+=1; while at<chars.len()&&chars[at].is_ascii_digit() { at+=1; } }
            let text: String = chars[from..at].iter().collect();
            let number = text.parse::<f64>().map_err(|_| Trouble::at(line,"this number is malformed"))?;
            out.push(Spanned { token: Token::Number(number), line }); continue;
        }
        if c.is_alphabetic()||c=='_'||c=='$' {
            let from=at;
            while at<chars.len()&&(chars[at].is_alphanumeric()||chars[at]=='_'||chars[at]=='$') { at+=1; }
            let text: String = chars[from..at].iter().collect();
            let token = match text.as_str() {
                "var"=>Token::Var,"let"=>Token::Let,"const"=>Token::Const,"function"=>Token::Function,"return"=>Token::Return,
                "if"=>Token::If,"else"=>Token::Else,"while"=>Token::While,"for"=>Token::For,
                "true"=>Token::True,"false"=>Token::False,"null"=>Token::Null,"undefined"=>Token::Undefined,
                "break"=>Token::Break,"continue"=>Token::Continue, _=>Token::Name(text),
            };
            out.push(Spanned { token, line }); continue;
        }
        if c=='"'||c=='\''||c=='`' {
            let quote=c; at+=1; let mut text=String::new();
            loop {
                if at>=chars.len() { return Err(Trouble::at(line,"this string never ends")); }
                match chars[at] {
                    ch if ch == quote => { at += 1; break; }
                    '\n'=>return Err(Trouble::at(line,"this string never ends")),
                    '\\' if at+1<chars.len() => { at+=1; text.push(match chars[at]{'n'=>'\n','t'=>'\t','\\'=>'\\','"'=>'"','\''=>'\'',other=>other}); at+=1; }
                    other=>{ text.push(other); at+=1; }
                }
            }
            out.push(Spanned { token: Token::Str(text), line }); continue;
        }
        let two = if at+1<chars.len() { Some((c, chars[at+1])) } else { None };
        let token = match two {
            Some(('=','='))=>Some(Token::Equal), Some(('!','='))=>Some(Token::NotEqual),
            Some(('<','='))=>Some(Token::LessOrEqual), Some(('>','='))=>Some(Token::GreaterOrEqual),
            Some(('&','&'))=>Some(Token::LogicalAnd), Some(('|','|'))=>Some(Token::LogicalOr), Some(('=','>'))=>Some(Token::Arrow),
            _=>None,
        };
        if let Some(token)=token { out.push(Spanned { token, line }); at+=2; continue; }
        let token = match c {
            '!'=>Token::Not,'+'=>Token::Plus,'-'=>Token::Minus,'*'=>Token::Star,'/'=>Token::Slash,'%'=>Token::Percent,
            '='=>Token::Assign,'<'=>Token::Less,'>'=>Token::Greater,
            '('=>Token::OpenParen,')'=>Token::CloseParen,'{'=>Token::OpenBrace,'}'=>Token::CloseBrace,
            '['=>Token::OpenBracket,']'=>Token::CloseBracket,','=>Token::Comma,'.'=>Token::Dot,';'=>Token::Semicolon,':'=>Token::Colon,
            other=>return Err(Trouble::at(line, alloc::format!("there is no use for {other:?} here"))),
        };
        out.push(Spanned { token, line }); at+=1;
    }
    out.push(Spanned { token: Token::End, line }); Ok(out)
}
