// crates/locaility-server/src/node/rpc_tunnel/chacha20poly1305.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Pure-Rust RFC 8439 ChaCha20-Poly1305 AEAD (zero external crates).

use crate::node_auth::constant_time_eq;

pub const KEY_LEN: usize = 32;
pub const COUNTER_96_LEN: usize = 12;
pub const TAG_LEN: usize = 16;

const BLOCK_LEN: usize = 64;

#[inline]
fn load_u32_le(b: &[u8]) -> u32 {
    u32::from_le_bytes([b[0], b[1], b[2], b[3]])
}

#[inline]
fn quarter_round(s: &mut [u32; 16], a: usize, b: usize, c: usize, d: usize) {
    s[a] = s[a].wrapping_add(s[b]);
    s[d] = (s[d] ^ s[a]).rotate_left(16);
    s[c] = s[c].wrapping_add(s[d]);
    s[b] = (s[b] ^ s[c]).rotate_left(12);
    s[a] = s[a].wrapping_add(s[b]);
    s[d] = (s[d] ^ s[a]).rotate_left(8);
    s[c] = s[c].wrapping_add(s[d]);
    s[b] = (s[b] ^ s[c]).rotate_left(7);
}

fn chacha20_block(
    key: &[u8; KEY_LEN],
    counter: u32,
    counter_96: &[u8; COUNTER_96_LEN],
) -> [u8; BLOCK_LEN] {
    let initial: [u32; 16] = [
        0x6170_7865,
        0x3320_646e,
        0x7962_2d32,
        0x6b20_6574,
        load_u32_le(&key[0..4]),
        load_u32_le(&key[4..8]),
        load_u32_le(&key[8..12]),
        load_u32_le(&key[12..16]),
        load_u32_le(&key[16..20]),
        load_u32_le(&key[20..24]),
        load_u32_le(&key[24..28]),
        load_u32_le(&key[28..32]),
        counter,
        load_u32_le(&counter_96[0..4]),
        load_u32_le(&counter_96[4..8]),
        load_u32_le(&counter_96[8..12]),
    ];
    let mut s = initial;
    for _ in 0..10 {
        quarter_round(&mut s, 0, 4, 8, 12);
        quarter_round(&mut s, 1, 5, 9, 13);
        quarter_round(&mut s, 2, 6, 10, 14);
        quarter_round(&mut s, 3, 7, 11, 15);
        quarter_round(&mut s, 0, 5, 10, 15);
        quarter_round(&mut s, 1, 6, 11, 12);
        quarter_round(&mut s, 2, 7, 8, 13);
        quarter_round(&mut s, 3, 4, 9, 14);
    }
    let mut out = [0u8; BLOCK_LEN];
    for i in 0..16 {
        out[4 * i..4 * i + 4].copy_from_slice(&s[i].wrapping_add(initial[i]).to_le_bytes());
    }
    out
}

fn chacha20_xor(
    key: &[u8; KEY_LEN],
    counter_96: &[u8; COUNTER_96_LEN],
    start_counter: u32,
    buf: &mut [u8],
) {
    let mut counter = start_counter;
    for chunk in buf.chunks_mut(BLOCK_LEN) {
        let stream = chacha20_block(key, counter, counter_96);
        for (dst, &ks) in chunk.iter_mut().zip(stream.iter()) {
            *dst ^= ks;
        }
        counter = counter.wrapping_add(1);
    }
}

struct Poly1305 {
    r: [u64; 5],
    s_pre: [u64; 4],
    pad_s: u128,
    h: [u64; 5],
}

impl Poly1305 {
    fn new(otk: &[u8; 32]) -> Self {
        let mut r_bytes = [0u8; 16];
        r_bytes.copy_from_slice(&otk[0..16]);
        r_bytes[3] &= 15;
        r_bytes[7] &= 15;
        r_bytes[11] &= 15;
        r_bytes[15] &= 15;
        r_bytes[4] &= 252;
        r_bytes[8] &= 252;
        r_bytes[12] &= 252;
        let r_u128 = u128::from_le_bytes(r_bytes);
        let r0 = (r_u128 & 0x03ff_ffff) as u64;
        let r1 = ((r_u128 >> 26) & 0x03ff_ffff) as u64;
        let r2 = ((r_u128 >> 52) & 0x03ff_ffff) as u64;
        let r3 = ((r_u128 >> 78) & 0x03ff_ffff) as u64;
        let r4 = ((r_u128 >> 104) & 0x03ff_ffff) as u64;

        let mut s_bytes = [0u8; 16];
        s_bytes.copy_from_slice(&otk[16..32]);
        let pad_s = u128::from_le_bytes(s_bytes);

        Self {
            r: [r0, r1, r2, r3, r4],
            s_pre: [r1 * 5, r2 * 5, r3 * 5, r4 * 5],
            pad_s,
            h: [0; 5],
        }
    }

    fn absorb_block(&mut self, block: &[u8; 16], hibit: u64) {
        let m = u128::from_le_bytes(*block);
        let h0 = self.h[0] + ((m & 0x03ff_ffff) as u64);
        let h1 = self.h[1] + (((m >> 26) & 0x03ff_ffff) as u64);
        let h2 = self.h[2] + (((m >> 52) & 0x03ff_ffff) as u64);
        let h3 = self.h[3] + (((m >> 78) & 0x03ff_ffff) as u64);
        let h4 = self.h[4] + ((m >> 104) as u64 | hibit);

        let [r0, r1, r2, r3, r4] = self.r;
        let [s1, s2, s3, s4] = self.s_pre;

        let d0 = u128::from(h0) * u128::from(r0)
            + u128::from(h1) * u128::from(s4)
            + u128::from(h2) * u128::from(s3)
            + u128::from(h3) * u128::from(s2)
            + u128::from(h4) * u128::from(s1);
        let mut d1 = u128::from(h0) * u128::from(r1)
            + u128::from(h1) * u128::from(r0)
            + u128::from(h2) * u128::from(s4)
            + u128::from(h3) * u128::from(s3)
            + u128::from(h4) * u128::from(s2);
        let mut d2 = u128::from(h0) * u128::from(r2)
            + u128::from(h1) * u128::from(r1)
            + u128::from(h2) * u128::from(r0)
            + u128::from(h3) * u128::from(s4)
            + u128::from(h4) * u128::from(s3);
        let mut d3 = u128::from(h0) * u128::from(r3)
            + u128::from(h1) * u128::from(r2)
            + u128::from(h2) * u128::from(r1)
            + u128::from(h3) * u128::from(r0)
            + u128::from(h4) * u128::from(s4);
        let mut d4 = u128::from(h0) * u128::from(r4)
            + u128::from(h1) * u128::from(r3)
            + u128::from(h2) * u128::from(r2)
            + u128::from(h3) * u128::from(r1)
            + u128::from(h4) * u128::from(r0);

        let mut c = d0 >> 26;
        let mut nh0 = (d0 as u64) & 0x03ff_ffff;
        d1 += c;
        c = d1 >> 26;
        let mut nh1 = (d1 as u64) & 0x03ff_ffff;
        d2 += c;
        c = d2 >> 26;
        let nh2 = (d2 as u64) & 0x03ff_ffff;
        d3 += c;
        c = d3 >> 26;
        let nh3 = (d3 as u64) & 0x03ff_ffff;
        d4 += c;
        c = d4 >> 26;
        let nh4 = (d4 as u64) & 0x03ff_ffff;
        nh0 += (c as u64) * 5;
        let c0 = nh0 >> 26;
        nh0 &= 0x03ff_ffff;
        nh1 += c0;

        self.h = [nh0, nh1, nh2, nh3, nh4];
    }

    fn absorb_padded16(&mut self, data: &[u8]) {
        let (chunks, rem) = data.as_chunks::<16>();
        for blk in chunks {
            self.absorb_block(blk, 1 << 24);
        }
        if !rem.is_empty() {
            let mut blk = [0u8; 16];
            blk[..rem.len()].copy_from_slice(rem);
            // RFC 8439 Section 2.8: pad16 zero-pads to a 16-byte multiple before
            // Poly1305 processes full 16-byte blocks (so hibit is still 1 << 24).
            self.absorb_block(&blk, 1 << 24);
        }
    }

    fn finalize(self) -> [u8; TAG_LEN] {
        let [mut h0, mut h1, mut h2, mut h3, mut h4] = self.h;
        let mut c = h1 >> 26;
        h1 &= 0x03ff_ffff;
        h2 += c;
        c = h2 >> 26;
        h2 &= 0x03ff_ffff;
        h3 += c;
        c = h3 >> 26;
        h3 &= 0x03ff_ffff;
        h4 += c;
        c = h4 >> 26;
        h4 &= 0x03ff_ffff;
        h0 += c * 5;
        c = h0 >> 26;
        h0 &= 0x03ff_ffff;
        h1 += c;

        let mut g0 = h0.wrapping_add(5);
        c = g0 >> 26;
        g0 &= 0x03ff_ffff;
        let mut g1 = h1.wrapping_add(c);
        c = g1 >> 26;
        g1 &= 0x03ff_ffff;
        let mut g2 = h2.wrapping_add(c);
        c = g2 >> 26;
        g2 &= 0x03ff_ffff;
        let mut g3 = h3.wrapping_add(c);
        c = g3 >> 26;
        g3 &= 0x03ff_ffff;
        let g4 = h4.wrapping_add(c).wrapping_sub(1 << 26);

        let select_g = (g4 >> 63).wrapping_sub(1);
        let keep_h = !select_g;
        h0 = (h0 & keep_h) | (g0 & select_g);
        h1 = (h1 & keep_h) | (g1 & select_g);
        h2 = (h2 & keep_h) | (g2 & select_g);
        h3 = (h3 & keep_h) | (g3 & select_g);
        h4 = (h4 & keep_h) | ((g4 & 0x03ff_ffff) & select_g);

        let acc = u128::from(h0)
            | (u128::from(h1) << 26)
            | (u128::from(h2) << 52)
            | (u128::from(h3) << 78)
            | (u128::from(h4) << 104);
        acc.wrapping_add(self.pad_s).to_le_bytes()
    }
}

fn compute_aead_tag(
    key: &[u8; KEY_LEN],
    counter_96: &[u8; COUNTER_96_LEN],
    aad: &[u8],
    ciphertext: &[u8],
) -> [u8; TAG_LEN] {
    let block0 = chacha20_block(key, 0, counter_96);
    let otk: &[u8; 32] = block0[0..32].try_into().expect("32-byte otk");
    let mut mac = Poly1305::new(otk);
    mac.absorb_padded16(aad);
    mac.absorb_padded16(ciphertext);
    let aad_len = (aad.len() as u64).to_le_bytes();
    let ct_len = (ciphertext.len() as u64).to_le_bytes();
    let lens: [u8; 16] = [
        aad_len[0], aad_len[1], aad_len[2], aad_len[3], aad_len[4], aad_len[5], aad_len[6],
        aad_len[7], ct_len[0], ct_len[1], ct_len[2], ct_len[3], ct_len[4], ct_len[5], ct_len[6],
        ct_len[7],
    ];
    mac.absorb_block(&lens, 1 << 24);
    mac.finalize()
}

pub fn seal(
    key: &[u8; KEY_LEN],
    counter_96: &[u8; COUNTER_96_LEN],
    aad: &[u8],
    plaintext: &[u8],
) -> (Vec<u8>, [u8; TAG_LEN]) {
    let mut ciphertext = plaintext.to_vec();
    chacha20_xor(key, counter_96, 1, &mut ciphertext);
    let tag = compute_aead_tag(key, counter_96, aad, &ciphertext);
    (ciphertext, tag)
}

pub fn open(
    key: &[u8; KEY_LEN],
    counter_96: &[u8; COUNTER_96_LEN],
    aad: &[u8],
    ciphertext: &[u8],
    tag: &[u8; TAG_LEN],
) -> Result<Vec<u8>, &'static str> {
    let expected = compute_aead_tag(key, counter_96, aad, ciphertext);
    if !constant_time_eq(&expected, tag) {
        return Err("ChaCha20-Poly1305 authentication tag mismatch");
    }
    let mut plaintext = ciphertext.to_vec();
    chacha20_xor(key, counter_96, 1, &mut plaintext);
    Ok(plaintext)
}
