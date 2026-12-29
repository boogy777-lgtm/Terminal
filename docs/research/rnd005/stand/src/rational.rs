//! Bounded exact rational. Fail closed on intermediate i128 overflow; never cast to float.
use serde_json::Value;
use std::cmp::Ordering;
pub type Check<T> = Result<T, &'static str>;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Q {
    n: i128,
    d: i128,
}
fn gcd(mut a: i128, mut b: i128) -> i128 {
    while b != 0 {
        let t = a % b;
        a = b;
        b = t;
    }
    a
}
impl Q {
    pub const ZERO: Self = Self { n: 0, d: 1 };
    pub const ONE: Self = Self { n: 1, d: 1 };
    pub fn integer(n: i128) -> Check<Self> {
        Self::new(n, 1)
    }
    pub fn new(mut n: i128, mut d: i128) -> Check<Self> {
        if d == 0 {
            return Err("zero_denominator");
        }
        if n == i128::MIN || d == i128::MIN {
            return Err("overflow");
        }
        if d < 0 {
            n = -n;
            d = -d
        }
        let g = gcd(n.abs(), d);
        Ok(Self { n: n / g, d: d / g })
    }
    pub fn decimal(s: &str) -> Check<Self> {
        if s.len() > 80 {
            return Err("overflow");
        }
        if let Some((a, b)) = s.split_once('/') {
            return Self::new(
                a.parse().map_err(|_| "decimal")?,
                b.parse().map_err(|_| "decimal")?,
            );
        }
        let (negative, s) = s.strip_prefix('-').map_or((false, s), |x| (true, x));
        let (a, b) = s.split_once('.').unwrap_or((s, ""));
        if a.is_empty()
            || s.ends_with('.')
            || !a.bytes().chain(b.bytes()).all(|c| c.is_ascii_digit())
            || b.len() > 28
        {
            return Err("decimal");
        }
        let n = format!("{}{a}{b}", if negative { "-" } else { "" })
            .parse()
            .map_err(|_| "overflow")?;
        Self::new(n, 10_i128.checked_pow(b.len() as u32).ok_or("overflow")?)
    }
    pub fn from(v: &Value) -> Check<Self> {
        if let Some(s) = v.as_str() {
            if s.contains('/') {
                return Err("decimal");
            }
            return Self::decimal(s);
        }
        if let Some(n) = v.as_i64() {
            return Self::integer(i128::from(n));
        }
        Err(if v.is_null() { "unknown" } else { "decimal" })
    }
    pub fn sign(self) -> i128 {
        self.n.signum()
    }
    pub fn int(self) -> Check<i128> {
        if self.d == 1 {
            Ok(self.n)
        } else {
            Err("integer")
        }
    }
    pub fn negated(self) -> Self {
        Self {
            n: -self.n,
            d: self.d,
        }
    }
    pub fn checked_add(self, b: Self) -> Check<Self> {
        let g = gcd(self.d, b.d);
        let x = b.d / g;
        let y = self.d / g;
        Self::new(
            self.n
                .checked_mul(x)
                .and_then(|v| b.n.checked_mul(y).and_then(|w| v.checked_add(w)))
                .ok_or("overflow")?,
            self.d.checked_mul(x).ok_or("overflow")?,
        )
    }
    pub fn checked_sub(self, b: Self) -> Check<Self> {
        self.checked_add(b.negated())
    }
    pub fn checked_mul(self, b: Self) -> Check<Self> {
        let a = gcd(self.n.abs(), b.d);
        let c = gcd(b.n.abs(), self.d);
        Self::new(
            (self.n / a).checked_mul(b.n / c).ok_or("overflow")?,
            (self.d / c).checked_mul(b.d / a).ok_or("overflow")?,
        )
    }
    pub fn checked_div(self, b: Self) -> Check<Self> {
        self.checked_mul(Self::new(b.d, b.n)?)
    }
    pub fn cmp_checked(self, b: Self) -> Check<Ordering> {
        if self.sign() != b.sign() {
            return Ok(self.sign().cmp(&b.sign()));
        }
        let g = gcd(self.d, b.d);
        Ok(self
            .n
            .checked_mul(b.d / g)
            .ok_or("overflow")?
            .cmp(&b.n.checked_mul(self.d / g).ok_or("overflow")?))
    }
    pub fn min(self, b: Self) -> Check<Self> {
        if self.cmp_checked(b)? == Ordering::Greater {
            Ok(b)
        } else {
            Ok(self)
        }
    }
    pub fn max(self, b: Self) -> Check<Self> {
        if self.cmp_checked(b)? == Ordering::Less {
            Ok(b)
        } else {
            Ok(self)
        }
    }
    pub fn floor_nonnegative(self) -> Check<Self> {
        if self.n < 0 {
            return Err("range");
        }
        Self::integer(self.n / self.d)
    }
    pub fn text(self) -> String {
        if self.d == 1 {
            return self.n.to_string();
        }
        let sign = if self.n < 0 { "-" } else { "" };
        let n = self.n.abs();
        let mut remainder = n % self.d;
        let mut s = format!("{sign}{}.", n / self.d);
        for _ in 0..28 {
            let Some(v) = remainder.checked_mul(10) else {
                break;
            };
            s.push(char::from(b'0' + (v / self.d) as u8));
            remainder = v % self.d;
            if remainder == 0 {
                return s;
            }
        }
        format!("{}/{}", self.n, self.d)
    }
    pub fn json(self) -> Value {
        Value::String(self.text())
    }
    pub fn approx(self, b: Self, tolerance: Self) -> Check<bool> {
        let d = self.checked_sub(b)?;
        Ok(d.max(d.negated())?.cmp_checked(tolerance)? != Ordering::Greater)
    }
}
