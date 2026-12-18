//! Numbers read as `serde_json` reads them (built without `float_roundtrip`, as this workspace
//! builds it), so the validator's range rule and the value read are one rule and match the old
//! `serde_json::Value` decoder bit for bit: a `u64` significand (digits past it are dropped or counted
//! into the exponent), then one multiply or divide by a power of ten. A number whose product is
//! infinite is out of range, which `serde_json` reports as an error, not infinity.

/// `1e0` to `1e308`, as `serde_json`'s table.
#[rustfmt::skip]
const POW10: [f64; 309] = [
    1e000, 1e001, 1e002, 1e003, 1e004, 1e005, 1e006, 1e007, 1e008, 1e009,
    1e010, 1e011, 1e012, 1e013, 1e014, 1e015, 1e016, 1e017, 1e018, 1e019,
    1e020, 1e021, 1e022, 1e023, 1e024, 1e025, 1e026, 1e027, 1e028, 1e029,
    1e030, 1e031, 1e032, 1e033, 1e034, 1e035, 1e036, 1e037, 1e038, 1e039,
    1e040, 1e041, 1e042, 1e043, 1e044, 1e045, 1e046, 1e047, 1e048, 1e049,
    1e050, 1e051, 1e052, 1e053, 1e054, 1e055, 1e056, 1e057, 1e058, 1e059,
    1e060, 1e061, 1e062, 1e063, 1e064, 1e065, 1e066, 1e067, 1e068, 1e069,
    1e070, 1e071, 1e072, 1e073, 1e074, 1e075, 1e076, 1e077, 1e078, 1e079,
    1e080, 1e081, 1e082, 1e083, 1e084, 1e085, 1e086, 1e087, 1e088, 1e089,
    1e090, 1e091, 1e092, 1e093, 1e094, 1e095, 1e096, 1e097, 1e098, 1e099,
    1e100, 1e101, 1e102, 1e103, 1e104, 1e105, 1e106, 1e107, 1e108, 1e109,
    1e110, 1e111, 1e112, 1e113, 1e114, 1e115, 1e116, 1e117, 1e118, 1e119,
    1e120, 1e121, 1e122, 1e123, 1e124, 1e125, 1e126, 1e127, 1e128, 1e129,
    1e130, 1e131, 1e132, 1e133, 1e134, 1e135, 1e136, 1e137, 1e138, 1e139,
    1e140, 1e141, 1e142, 1e143, 1e144, 1e145, 1e146, 1e147, 1e148, 1e149,
    1e150, 1e151, 1e152, 1e153, 1e154, 1e155, 1e156, 1e157, 1e158, 1e159,
    1e160, 1e161, 1e162, 1e163, 1e164, 1e165, 1e166, 1e167, 1e168, 1e169,
    1e170, 1e171, 1e172, 1e173, 1e174, 1e175, 1e176, 1e177, 1e178, 1e179,
    1e180, 1e181, 1e182, 1e183, 1e184, 1e185, 1e186, 1e187, 1e188, 1e189,
    1e190, 1e191, 1e192, 1e193, 1e194, 1e195, 1e196, 1e197, 1e198, 1e199,
    1e200, 1e201, 1e202, 1e203, 1e204, 1e205, 1e206, 1e207, 1e208, 1e209,
    1e210, 1e211, 1e212, 1e213, 1e214, 1e215, 1e216, 1e217, 1e218, 1e219,
    1e220, 1e221, 1e222, 1e223, 1e224, 1e225, 1e226, 1e227, 1e228, 1e229,
    1e230, 1e231, 1e232, 1e233, 1e234, 1e235, 1e236, 1e237, 1e238, 1e239,
    1e240, 1e241, 1e242, 1e243, 1e244, 1e245, 1e246, 1e247, 1e248, 1e249,
    1e250, 1e251, 1e252, 1e253, 1e254, 1e255, 1e256, 1e257, 1e258, 1e259,
    1e260, 1e261, 1e262, 1e263, 1e264, 1e265, 1e266, 1e267, 1e268, 1e269,
    1e270, 1e271, 1e272, 1e273, 1e274, 1e275, 1e276, 1e277, 1e278, 1e279,
    1e280, 1e281, 1e282, 1e283, 1e284, 1e285, 1e286, 1e287, 1e288, 1e289,
    1e290, 1e291, 1e292, 1e293, 1e294, 1e295, 1e296, 1e297, 1e298, 1e299,
    1e300, 1e301, 1e302, 1e303, 1e304, 1e305, 1e306, 1e307, 1e308,
];

/// Reads digits into a `u64` until one more would overflow it (`serde_json`'s `overflow!`).
struct Sig {
    value: u64,
    /// Digits taken into `value`.
    taken: i32,
    /// A digit did not fit: it and every later digit of this run are left out.
    full: bool,
}

impl Sig {
    fn push(&mut self, d: u8) {
        if self.full {
            return;
        }
        match self.value.checked_mul(10).and_then(|v| v.checked_add(u64::from(d))) {
            Some(v) => {
                self.value = v;
                self.taken = self.taken.saturating_add(1);
            }
            None => self.full = true,
        }
    }
}

/// The value of the number `b` (already checked against the grammar), or `None` when it is out of
/// range; `serde_json::from_slice::<f64>` gives the same.
pub(super) fn read_f64(b: &[u8]) -> Option<f64> {
    let (positive, b) = match b.split_first() {
        Some((b'-', rest)) => (false, rest),
        _ => (true, b),
    };
    let int_end = b.iter().position(|c| !c.is_ascii_digit()).unwrap_or(b.len());
    let (int, rest) = b.split_at(int_end);
    let mut sig = Sig { value: 0, taken: 0, full: false };
    for d in int {
        sig.push(d.wrapping_sub(b'0'));
    }
    // An integer part that overflowed counts its dropped digits into the exponent.
    let dropped = i32::try_from(int.len()).unwrap_or(i32::MAX).saturating_sub(sig.taken);
    let (frac, rest) = match rest.split_first() {
        Some((b'.', r)) => r.split_at(r.iter().position(|c| !c.is_ascii_digit()).unwrap_or(r.len())),
        _ => (&[][..], rest),
    };
    if frac.is_empty() && rest.is_empty() && !sig.full {
        #[allow(clippy::cast_precision_loss)] // as `serde_json`: `u64` to `f64`, rounding
        let f = sig.value as f64;
        return Some(if positive { f } else { -f });
    }
    // The fraction's digits continue the significand until one does not fit (a fresh run).
    sig.full = false;
    let before = sig.taken;
    for d in frac {
        sig.push(d.wrapping_sub(b'0'));
    }
    let exponent = dropped.saturating_sub(sig.taken.saturating_sub(before));
    match rest.split_first() {
        Some((b'e' | b'E', e)) => with_exponent(positive, sig.value, exponent, e),
        _ => from_parts(positive, sig.value, exponent),
    }
}

/// The exponent part after `e`, added to `start`.
fn with_exponent(positive: bool, sig: u64, start: i32, e: &[u8]) -> Option<f64> {
    let (positive_exp, digits) = match e.split_first() {
        Some((b'-', d)) => (false, d),
        Some((b'+', d)) => (true, d),
        _ => (true, e),
    };
    let mut exp: i32 = 0;
    for d in digits {
        let Some(x) = exp.checked_mul(10).and_then(|x| x.checked_add(i32::from(d.wrapping_sub(b'0')))) else {
            // An exponent past `i32`: out of range upward, zero downward (or for a zero significand).
            return (sig == 0 || !positive_exp).then_some(if positive { 0.0 } else { -0.0 });
        };
        exp = x;
    }
    let exp = if positive_exp { start.saturating_add(exp) } else { start.saturating_sub(exp) };
    from_parts(positive, sig, exp)
}

/// `significand * 10^exponent`, as `serde_json`'s `f64_from_parts`.
fn from_parts(positive: bool, sig: u64, mut exponent: i32) -> Option<f64> {
    #[allow(clippy::cast_precision_loss)] // as `serde_json`
    let mut f = sig as f64;
    loop {
        if let Some(&pow) = usize::try_from(exponent.unsigned_abs()).ok().and_then(|i| POW10.get(i)) {
            if exponent >= 0 {
                f *= pow;
                if f.is_infinite() {
                    return None;
                }
            } else {
                f /= pow;
            }
            break;
        }
        if f == 0.0 {
            break;
        }
        if exponent >= 0 {
            return None;
        }
        f /= 1e308;
        exponent = exponent.saturating_add(308);
    }
    Some(if positive { f } else { -f })
}
