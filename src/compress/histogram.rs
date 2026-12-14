//! Literal-symbols histogram (mirrors C `HIST_countFast_wksp`).

pub(crate) fn histogram(data: &[u8]) -> [u32; 256] {
    // 1024: midpoint between C thresholds 500 (SVE2) and 1500 (x86_64);
    // the 4way variant pays 3 extra memsets + merge overhead that only
    // pays off for larger inputs. Benchmark TBD.
    if data.len() < 1024 {
        histogram_1way(data)
    } else {
        histogram_4way_u64(data)
    }
}

fn histogram_1way(data: &[u8]) -> [u32; 256] {
    let mut counts = [0u32; 256];
    for &byte in data {
        counts[byte as usize] += 1;
    }
    counts
}

#[inline(never)]
fn histogram_4way_u64(data: &[u8]) -> [u32; 256] {
    let mut c0 = [0u32; 256];
    let mut c1 = [0u32; 256];
    let mut c2 = [0u32; 256];
    let mut c3 = [0u32; 256];

    let (chunks, remainder) = data.as_chunks::<8>();

    for chunk in chunks {
        let word = u64::from_le_bytes(*chunk);

        c0[(word & 0xff) as usize] += 1;
        c1[((word >> 8) & 0xff) as usize] += 1;
        c2[((word >> 16) & 0xff) as usize] += 1;
        c3[((word >> 24) & 0xff) as usize] += 1;

        c0[((word >> 32) & 0xff) as usize] += 1;
        c1[((word >> 40) & 0xff) as usize] += 1;
        c2[((word >> 48) & 0xff) as usize] += 1;
        c3[(word >> 56) as usize] += 1;
    }

    for &byte in remainder {
        c0[byte as usize] += 1;
    }

    for i in 0..256 {
        c0[i] += c1[i] + c2[i] + c3[i];
    }

    c0
}
