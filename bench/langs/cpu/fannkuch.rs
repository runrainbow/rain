// fannkuch-redux (Benchmarks Game): see fannkuch.rn.
fn main() {
    let n: usize = std::hint::black_box(11);
    let mut perm1: Vec<i64> = (0..n as i64).collect();
    let mut perm = vec![0i64; n];
    let mut count = vec![0i64; n];
    let (mut max_flips, mut checksum, mut perm_count): (i64, i64, i64) = (0, 0, 0);
    let mut r = n;
    loop {
        while r != 1 {
            count[r - 1] = r as i64;
            r -= 1;
        }
        perm.copy_from_slice(&perm1);
        let mut flips = 0i64;
        let mut k = perm[0] as usize;
        while k != 0 {
            let (mut lo, mut hi) = (0, k);
            while lo < hi {
                perm.swap(lo, hi);
                lo += 1;
                hi -= 1;
            }
            flips += 1;
            k = perm[0] as usize;
        }
        max_flips = max_flips.max(flips);
        checksum += if perm_count % 2 == 0 { flips } else { -flips };
        loop {
            if r == n {
                println!("{checksum}");
                println!("{max_flips}");
                return;
            }
            let first = perm1[0];
            for i in 0..r {
                perm1[i] = perm1[i + 1];
            }
            perm1[r] = first;
            count[r] -= 1;
            if count[r] > 0 {
                break;
            }
            r += 1;
        }
        perm_count += 1;
    }
}
