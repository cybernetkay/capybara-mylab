//! Les variantes Paradise partagent la table de biomes et sont reconnues
//! par leur nom de fichier. My Lab a un chargeur et un ecran propres.

use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Edition {
    Earth,
    Water,
    Sky,
    Land,
    JadeForest,
    MyLab,
    /// Nom de fichier muet, ou dump d'une autre provenance.
    #[default]
    Inconnue,
}

impl Edition {
    pub fn from_flash(flash: &[u8], path: &Path) -> Self {
        const MARKER: &[u8] = b"PSID_OW01_MYLAB\0";
        let native_lab = flash.get(0x10_0000..).is_some_and(|main| {
            main.starts_with(b"SN_FWIN\0") && main.windows(MARKER.len()).any(|bytes| bytes == MARKER)
        });
        if native_lab {
            Edition::MyLab
        } else {
            Self::depuis_le_nom(path)
        }
    }

    /// Reconnait l'edition au nom du fichier, sans tenir compte de la casse.
    ///
    /// L'ordre compte : « jade forest » doit etre teste avant « land », sinon
    /// un nom qui contient les deux mots serait mal classe.
    pub fn depuis_le_nom(chemin: &Path) -> Self {
        let nom = chemin
            .file_name()
            .map(|s| s.to_string_lossy().to_lowercase())
            .unwrap_or_default();
        for (motif, edition) in [
            ("jade", Edition::JadeForest),
            ("forest", Edition::JadeForest),
            ("water", Edition::Water),
            ("earth", Edition::Earth),
            ("sky", Edition::Sky),
            ("land", Edition::Land),
        ] {
            if nom.contains(motif) {
                return edition;
            }
        }
        Edition::Inconnue
    }

    pub fn nom(&self) -> &'static str {
        match self {
            Edition::Earth => "Earth",
            Edition::Water => "Water",
            Edition::Sky => "Sky",
            Edition::Land => "Land",
            Edition::JadeForest => "Jade Forest",
            Edition::MyLab => "My Lab",
            Edition::Inconnue => "edition inconnue",
        }
    }
}
