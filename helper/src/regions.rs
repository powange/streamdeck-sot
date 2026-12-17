//! Azure region of an IPv4 address, from the table embedded at build time (see build.rs).

use std::net::Ipv4Addr;

pub struct Regions {
    /// (network, mask, index in `names`).
    prefixes: Vec<(u32, u32, usize)>,
    names: Vec<String>,
}

impl Regions {
    /// The table embedded at build time (empty when the build had no azure-ranges.txt).
    pub fn embedded() -> Self {
        Self::parse(include_str!(concat!(env!("OUT_DIR"), "/azure-ranges.txt")))
    }

    /// Parses lines of "a.b.c.d/len region"; anything else is skipped.
    pub fn parse(table: &str) -> Self {
        let mut names: Vec<String> = Vec::new();
        let mut prefixes = Vec::new();
        for line in table.lines() {
            let mut parts = line.split_whitespace();
            let (Some(cidr), Some(region)) = (parts.next(), parts.next()) else { continue };
            let Some((ip, len)) = cidr.split_once('/') else { continue };
            let (Ok(ip), Ok(len)) = (ip.parse::<Ipv4Addr>(), len.parse::<u32>()) else { continue };
            if len > 32 {
                continue;
            }
            let mask = if len == 0 { 0 } else { u32::MAX << (32 - len) };
            let index = match names.iter().position(|name| name == region) {
                Some(index) => index,
                None => {
                    names.push(region.to_string());
                    names.len() - 1
                }
            };
            prefixes.push((u32::from(ip) & mask, mask, index));
        }
        Regions { prefixes, names }
    }

    pub fn len(&self) -> usize {
        self.prefixes.len()
    }

    /// Region of the longest matching prefix.
    pub fn lookup(&self, ip: &str) -> Option<&str> {
        let ip = u32::from(ip.parse::<Ipv4Addr>().ok()?);
        self.prefixes
            .iter()
            .filter(|(network, mask, _)| ip & mask == *network)
            .max_by_key(|(_, mask, _)| mask.count_ones())
            .map(|(_, _, index)| self.names[*index].as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn longest_prefix_wins() {
        let regions = Regions::parse("20.0.0.0/8 eastus\n20.33.48.0/22 westeurope\nbad line\n");
        assert_eq!(regions.lookup("20.33.49.115"), Some("westeurope"));
        assert_eq!(regions.lookup("20.1.2.3"), Some("eastus"));
        assert_eq!(regions.lookup("51.1.2.3"), None);
        assert_eq!(regions.lookup("not an ip"), None);
    }
}
