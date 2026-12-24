//! Short invite codes such as `K7QM-2XRD`.
//!
//! The code never contains your PC's identity. Both sides turn it into the same secret key. The
//! inviter publishes a small signed record under that key saying "this is my PC", and the friend
//! looks it up. The deliberately slow conversion makes trying out codes hopeless.
use crate::log;
use anyhow::{Context, Result, anyhow, bail};
use iroh::{
    EndpointId, SecretKey,
    address_lookup::{EndpointData, EndpointInfo, PkarrRelayClient, UserData},
};

/// No I, L, O or U, so nothing looks alike when read or typed.
const LETTERS: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
const LEN: usize = 8;

/// A new random code in its normal form: eight letters without the dash.
pub fn generate() -> String {
    loop {
        let c: String = rand::random::<[u8; LEN]>().iter().map(|b| LETTERS[(b % 32) as usize] as char).collect();
        // A digit tells codes apart from ordinary words like "well-done" in a chat message.
        if c.bytes().any(|b| b.is_ascii_digit()) {
            return c;
        }
    }
}

/// `K7QM2XRD` -> `K7QM-2XRD`
pub fn pretty(code: &str) -> String {
    format!("{}-{}", &code[..LEN / 2], &code[LEN / 2..])
}

/// Accepts lower case, missing or extra dashes and spaces, and the usual mix-ups (O for 0, I for 1).
fn normal(s: &str) -> Option<String> {
    let mut out = String::new();
    for c in s.chars() {
        match c.to_ascii_uppercase() {
            ' ' | '-' | '–' | '—' | '`' | '\t' | '\r' | '\n' => {}
            'O' => out.push('0'),
            'I' | 'L' => out.push('1'),
            c if c.is_ascii() && LETTERS.contains(&(c as u8)) => out.push(c),
            _ => return None,
        }
    }
    (out.len() == LEN).then_some(out)
}

/// Finds a code in what someone typed, or in a whole chat message.
pub fn find(text: &str) -> Option<String> {
    normal(text).or_else(|| {
        text.split(|c: char| !(c.is_ascii_alphanumeric() || c == '-'))
            .filter(|w| w.len() == LEN + 1 && w.as_bytes()[LEN / 2] == b'-' && w.bytes().any(|b| b.is_ascii_digit()))
            .find_map(normal)
    })
}

/// The key the record is published under, and the one-time password for the inviter's PC.
fn derive(code: &str) -> Result<(SecretKey, String)> {
    let params = argon2::Params::new(64 * 1024, 3, 1, Some(48)).map_err(|e| anyhow!("{e}"))?;
    let mut out = [0u8; 48];
    argon2::Argon2::new(argon2::Algorithm::Argon2id, argon2::Version::V0x13, params)
        .hash_password_into(code.as_bytes(), b"blink invite code", &mut out)
        .map_err(|e| anyhow!("{e}"))?;
    let key: [u8; 32] = out[..32].try_into()?;
    Ok((SecretKey::from_bytes(&key), out[32..].iter().map(|b| format!("{b:02x}")).collect()))
}

async fn derived(code: &str) -> Result<(SecretKey, String)> {
    let code = code.to_string();
    tokio::task::spawn_blocking(move || derive(&code)).await?
}

/// The one-time password that belongs to a code.
pub async fn token(code: &str) -> Result<String> {
    Ok(derived(code).await?.1)
}

/// Makes the code lead to this PC.
pub async fn publish(client: &PkarrRelayClient, code: &str, me: EndpointId) -> Result<()> {
    let (key, _) = derived(code).await?;
    let data = EndpointData::default().with_user_data(me.to_z32().parse::<UserData>()?);
    let packet = EndpointInfo::from_parts(key.public(), data).to_pkarr_signed_packet(&key, 60)?;
    Ok(client.publish(&packet).await?)
}

/// Finds the PC a code leads to, and its one-time password.
pub async fn resolve(client: &PkarrRelayClient, code: &str) -> Result<(EndpointId, String)> {
    let (key, token) = derived(code).await?;
    let packet = match client.resolve(key.public()).await {
        Ok(p) => p,
        // The library hides the status code, but words "the server said no" differently from
        // "couldn't reach the server".
        Err(e) => {
            let e = format!("{e:#} {e:?}");
            log!("code lookup failed: {e}");
            if e.contains("Error resolving http request") {
                bail!("No room has this code. Check it, or ask for a new one");
            }
            bail!("Couldn't look up the code. Check your internet connection");
        }
    };
    let info = EndpointInfo::from_pkarr_signed_packet(&packet)?;
    let id = info.user_data().context("This code is damaged. Ask for a new one")?;
    Ok((EndpointId::from_z32(id.as_ref())?, token))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_survive_how_people_type_them() {
        for s in ["K7QM-2XRD", "k7qm2xrd", " k7qm 2xrd\n", "K7QM–2XRD", "`K7QM-2XRD`"] {
            assert_eq!(find(s).as_deref(), Some("K7QM2XRD"), "{s}");
        }
        assert_eq!(find("o7im-2xrl").as_deref(), Some("071M2XR1"));
        assert_eq!(find("Ana: here you go K7QM-2XRD, well-done!").as_deref(), Some("K7QM2XRD"));
    }

    #[test]
    fn ordinary_text_is_not_a_code() {
        for s in ["", "hello", "that was well-done my friend", "K7QM-2XR", "https://example.com/a-b"] {
            assert_eq!(find(s), None, "{s}");
        }
    }

    #[test]
    fn new_codes_are_valid_and_lead_to_distinct_keys() {
        let (a, b) = (generate(), generate());
        assert_eq!(find(&pretty(&a)), Some(a.clone()));
        let (x, y) = (derive(&a).unwrap(), derive(&b).unwrap());
        assert_ne!(x.0.public(), y.0.public());
        assert_ne!(x.1, y.1);
        assert_eq!(derive(&a).unwrap().1, x.1);
    }
}
