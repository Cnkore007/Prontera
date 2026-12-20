use std::hint::black_box;

pub fn constant_time_eq(left: &[u8; 16], right: &[u8; 16]) -> bool {
    let mut difference = 0u8;
    for index in 0..16 {
        difference |= black_box(left[index] ^ right[index]);
    }
    black_box(difference) == 0
}

pub fn random_secret() -> [u8; 16] {
    use rand::RngCore;
    let mut secret = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut secret);
    secret
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn comparison_checks_every_byte_and_random_secrets_rotate() {
        let secret = random_secret();
        assert!(constant_time_eq(&secret, &secret));
        for index in 0..16 {
            let mut wrong = secret;
            wrong[index] ^= 1;
            assert!(!constant_time_eq(&secret, &wrong));
        }
        assert_ne!(secret, random_secret());
    }
}
