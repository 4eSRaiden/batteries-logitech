//! Estimation facultative de la charge du seul PRO X Wireless (046D:0ABA).
//! Le modèle de décharge est lu dans l’installation G HUB locale. Aucune
//! table constructeur n’est redistribuée. Appeler uniquement sur batterie.
use roxmltree::{Document, Node};
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Read;
use std::path::Path;
use std::sync::OnceLock;

const SOURCE: &str = "profil G HUB";
const FILE: &str = "pro_x_wireless_headset_battery.xml";
const MAX_BYTES: u64 = 2 * 1024 * 1024;

#[derive(Debug)]
struct Curve(Vec<(u16, f64)>);

impl Curve {
    fn at(&self, mv: u16) -> Option<u8> {
        let v = match self.0.binary_search_by_key(&mv, |p| p.0) {
            Ok(i) => self.0[i].1,
            Err(i) if i > 0 && i < self.0.len() => {
                let (lo, a) = self.0[i - 1];
                let (hi, b) = self.0[i];
                a + (b - a) * f64::from(mv - lo) / f64::from(hi - lo)
            }
            // Ne pas extrapoler à 0 ou 100 % hors des tensions documentées.
            _ => return None,
        };
        Some(v.round().clamp(0.0, 100.0) as u8)
    }
}

fn hexid(value: &str) -> Option<u16> {
    let v = value.trim();
    u16::from_str_radix(v.strip_prefix("0x").or_else(|| v.strip_prefix("0X"))?, 16).ok()
}

fn parse_model(xml: &str) -> Option<Curve> {
    let doc = Document::parse(xml).ok()?;
    let root = doc.root_element();
    if !root.has_tag_name("powermodel")
        || hexid(root.attribute("vid")?)? != 0x046d
        || hexid(root.attribute("pid")?)? != 0x0aba
    {
        return None;
    }
    let battery = root.children().find(|c| c.has_tag_name("battery"))?;
    // Le format "default" de ce profil est [minutes, tension V, mAh consommés].
    // La table avec un pourcentage explicite dans CE fichier est réservée à la
    // charge sur câble : l’utiliser ici inverserait le sens de la mesure.
    let curve = battery
        .children()
        .find(|c| c.has_tag_name("discharge") && c.attribute("format") == Some("default"))?;
    // Les doublons en tension sont plusieurs mesures prises sur un même palier.
    let mut groups = BTreeMap::<u16, (f64, u32)>::new();
    let mut previous_time = -1.0;
    let mut total = 0.0;
    for segment in curve.children().filter(Node::is_text) {
        for line in segment
            .text()?
            .lines()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let mut fields = line.split(',').map(|s| s.trim().parse::<f64>().ok());
            let (time, volts, mah) = (fields.next()??, fields.next()??, fields.next()??);
            if fields.next().is_some()
                || !time.is_finite()
                || time < 0.0
                || time <= previous_time
                || !volts.is_finite()
                || !(1.0..=6.0).contains(&volts)
                || !mah.is_finite()
                || mah < total
            {
                return None;
            }
            previous_time = time;
            total = mah;
            let (sum, count) = groups.entry((volts * 1000.0).round() as u16).or_default();
            *sum += mah;
            if !sum.is_finite() {
                return None;
            }
            *count += 1;
        }
    }
    if groups.len() < 2 || total <= 0.0 {
        return None;
    }

    // Après regroupement à 1 mV, assurer une estimation croissante avec la
    // tension. La régression isotonique pondère chaque palier par son nombre
    // d’échantillons et ne modifie pas les points déjà ordonnés.
    let mut points = Vec::with_capacity(groups.len());
    let mut pools: Vec<(usize, f64, u32)> = Vec::new(); // début, somme des %, effectif
    for (mv, (sum, n)) in groups {
        let pct = (1.0 - (sum / f64::from(n)) / total) * 100.0;
        if !pct.is_finite() {
            return None;
        }
        let mut pool = (points.len(), pct * f64::from(n), n);
        while let Some(&(start, old_sum, old_n)) = pools.last() {
            if old_sum / f64::from(old_n) <= pool.1 / f64::from(pool.2) {
                break;
            }
            pools.pop();
            pool = (start, old_sum + pool.1, old_n + pool.2);
        }
        pools.push(pool);
        points.push((mv, pct));
    }
    for i in 0..pools.len() {
        let (start, sum, n) = pools[i];
        let end = pools.get(i + 1).map(|p| p.0).unwrap_or(points.len());
        for p in &mut points[start..end] {
            p.1 = sum / f64::from(n);
        }
    }
    Some(Curve(points))
}

fn read_model(path: &Path) -> Option<Curve> {
    let mut xml = String::new();
    File::open(path)
        .ok()?
        .take(MAX_BYTES + 1)
        .read_to_string(&mut xml)
        .ok()?;
    if xml.len() as u64 > MAX_BYTES {
        return None;
    }
    parse_model(&xml)
}

fn load_from(depots: &Path) -> Option<Curve> {
    let mut revisions: Vec<_> = fs::read_dir(depots)
        .ok()?
        .flatten()
        .filter_map(|e| {
            let version = e.file_name().to_str()?.parse::<u64>().ok()?;
            e.file_type().ok()?.is_dir().then(|| (version, e.path()))
        })
        .collect();
    revisions.sort_unstable_by_key(|r| std::cmp::Reverse(r.0));
    revisions
        .into_iter()
        .find_map(|(_, p)| read_model(&p.join("pro_headset").join(FILE)))
}

/// Retourne une estimation arrondie et sa provenance, ou None si l’estimation
/// n’est pas justifiée. Le modèle et son absence sont mis en cache jusqu’à la sortie.
pub fn estimate(mv: u16) -> Option<(u8, &'static str)> {
    static MODEL: OnceLock<Option<Curve>> = OnceLock::new();
    let c = MODEL
        .get_or_init(|| {
            let base = std::env::var_os("ProgramData")?;
            load_from(&Path::new(&base).join("LGHUB").join("depots"))
        })
        .as_ref()?;
    Some((c.at(mv)?, SOURCE))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn xml(pid: &str, text: &str) -> String {
        format!(
            r#"<powermodel vid="0x046D" pid="{pid}"><battery><discharge format="default"><![CDATA[{text}]]></discharge><charging format="charging_topping"><ascending>3.8,2.8</ascending></charging></battery></powermodel>"#
        )
    }
    #[test]
    fn decharge_palier_moyen_et_interpolation_sans_extrapolation() {
        let c = parse_model(&xml("0x0aba", "1,4.0,0\n2,3.8,20\n3,3.8,40\n4,3.4,100")).unwrap();
        assert_eq!(c.at(3800), Some(70));
        assert_eq!(c.at(3900), Some(85));
        assert_eq!(c.at(3400), Some(0));
        assert_eq!(c.at(4000), Some(100));
        assert_eq!(c.at(3399), None);
        assert_eq!(c.at(4001), None);
    }
    #[test]
    fn tension_non_monotone_sur_le_banc() {
        let c = parse_model(&xml("0X0ABA", "1,4.1,0\n2,3.75,20\n3,3.80,40\n4,3.4,100")).unwrap();
        assert_eq!(c.at(3750), Some(70));
        assert_eq!(c.at(3800), Some(70));
    }
    #[test]
    fn rejette_mauvais_profil_et_donnees_ambigues() {
        assert!(parse_model(&xml("0x0af7", "0,4.0,0\n1,3.5,100")).is_none());
        for data in [
            "",
            "1,3.8,0\n2,3.4,0",
            "1,3.9,5\n2,3.4,4",
            "1,3.9,0\n2,NaN,100",
            "1,3.9,0\n2,3.5,100,2",
            "1,3.9,10\n0,3.5,100",
        ] {
            assert!(parse_model(&xml("0x0aba", data)).is_none());
        }
        assert!(parse_model(r#"<powermodel vid="0x46d" pid="0x0aba"><battery><charging format="default">3.4,10</charging></battery></powermodel>"#).is_none());
    }
}
