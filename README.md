# Batteries Logitech pour Windows 11

Suis ta souris et ton casque Logitech près de l’horloge et ajoute les accessoires Bluetooth ou USB de ton choix, y compris d’autres marques. Chacun a sa propre icône. Le pictogramme identifie sa catégorie, le nombre donne son niveau et le survol précise son nom.

![Exemples des icônes de souris et de casque avec niveau mesuré, estimation, niveau bas et dernière mesure mémorisée.](docs/apercu-icones.png)

## Installer

1. Télécharge l’archive Windows x64 depuis la [dernière version](https://github.com/RaidenIvy/batteries-logitech/releases/latest) et extrais-la.
2. Double-clique sur `BatteriesLogitech.exe`. Il s’installe pour ton compte, sans droits administrateur ni installation de Rust. Une seule instance tourne par session, sans console.
3. Si Windows replie une icône, fais-la glisser du chevron vers l’horloge. L’utilitaire conserve les deux identifiants historiques et attribue aux accessoires un identifiant stable.

Le démarrage à l’ouverture de session est activé à l’installation. Tu peux le décocher dans le menu au clic droit sur l’une ou l’autre icône. Ce menu permet aussi d’actualiser les niveaux ou de quitter. Une lecture suit les changements de connexion, la sortie de veille et, à défaut, intervient toutes les 60 secondes.

## Ajouter un clavier, une enceinte ou un autre accessoire

1. Associe l’appareil à Windows en Bluetooth, ou branche-le en USB.
2. Fais un **clic droit sur une icône → Appareils supplémentaires**, puis coche son nom. Utilise **Actualiser maintenant** si tu viens de le connecter.
3. Une icône indépendante apparaît. Décoche le même nom pour la retirer. La sélection est gardée à la prochaine ouverture de session.

Tu peux suivre plusieurs accessoires de même catégorie. Les pictogrammes distinguent les souris, claviers, casques, enceintes, manettes, stylets et autres périphériques. Aucun accessoire supplémentaire n’est épinglé par défaut. Un appareil associé peut être proposé même hors connexion. Un « ? » signifie qu’il manque une mesure exploitable. Pour un appareil épinglé qui se déconnecte, les deux marques ambre et la limite de mémoire de trois heures s’appliquent aussi.

![Exemples pour un clavier, une manette, une enceinte, un stylet et un autre appareil.](docs/appareils-supplementaires.png)

## Lire les icônes

| Affichage | Signification |
|---|---|
| Nombre avec ou sans `%` | Pourcentage reçu de l’appareil. Le signe est omis s’il réduit trop les chiffres. |
| `≈` ou `V` | Pourcentage estimé du casque ou tension mesurée en volts. |
| Fond rouge sombre | Niveau en direct de **20 % ou moins**, mesuré ou estimé. |
| `+` ou `P` | Casque en charge ou charge complète, en mode estimation. |
| `F` ou `C` | Niveau qualitatif « Faible » ou « Critique ». |
| Deux traits ambre | Appareil déconnecté. Sa dernière mesure reste visible jusqu’à trois heures après la lecture. Son heure figure au survol. |
| Tiret gris ou `?` | Déconnecté sans mesure récente, ou niveau indisponible. |

## Compatibilité

L’utilitaire cherche d’abord le [niveau de batterie publié par Windows](https://learn.microsoft.com/en-us/windows/win32/properties/props-system-devices-batterylife). En Bluetooth classique, la disponibilité dépend du pilote et des profils de l’accessoire. Pour un appareil associé en **Bluetooth basse consommation (BLE)**, le logiciel peut aussi lire le service de batterie standard. Il réserve cette interrogation aux appareils suivis. En USB, les accessoires supplémentaires doivent exposer une batterie identifiable à Windows. Un récepteur propriétaire sans jauge standard peut nécessiter un lecteur propre au modèle.

Deux modèles disposent d’une lecture USB dédiée via le protocole Logitech HID++.

| Modèle | Connexion prise en charge | Résultat |
|---|---|---|
| Souris PRO X SUPERLIGHT | Récepteur LIGHTSPEED `046D:C547` (souris `4093`) ou câble `046D:C094` | Pourcentage ou libellé transmis par la souris. |
| Casque PRO X Wireless Gaming Headset | Récepteur LIGHTSPEED `046D:0ABA` | Tension et état de charge. Estimation du pourcentage sur batterie. |

L’option **Estimer le % du casque**, activée par défaut, utilise le profil de décharge de ce modèle installé localement par Logitech G HUB. G HUB peut rester fermé. Si la tension sort de la plage du profil, si celui-ci manque ou est invalide, les volts restent affichés. L’estimation dépend notamment de l’usure de la batterie. Décoche l’option pour revenir aux volts.

### JBL Flip 3 en Bluetooth classique

Dans **Appareils supplémentaires**, coche **JBL Flip 3**. Si Windows ne fournit pas la batterie, l’utilitaire peut interroger directement cette enceinte connectée via son port série Bluetooth (SPP). Cette lecture dédiée vise la Flip 3 d’origine. Les Flip 3 SE, Essential et autres générations ne sont pas couvertes par ce lecteur.

L’icône affiche le pourcentage envoyé par l’enceinte. Le survol indique aussi son équivalent en cinq barres et l’état de charge. Par exemple, un relevé de 60 % donne **3/5**. Les barres sont une représentation du pourcentage par tranches de 20 points. Le logiciel ne prétend pas lire individuellement les cinq voyants physiques. Une déconnexion conserve la dernière mesure selon la règle habituelle des trois heures. Une réponse absente, tronquée ou non reconnue ne crée pas de mesure.

L’utilitaire envoie seulement la demande d’information, puis ferme le port. Il ne s’appaire pas à nouveau, ne change aucun réglage audio et ne met pas à jour le micrologiciel. La [liste des transports d’OpenJBL](https://github.com/NiceDayZc/openjbl/blob/a5f14180233b0885bbc85ad511f5c55b1906a126/docs/SUPPORTED_MODELS.md) identifie le port série pour ce modèle. Le [lecteur du champ batterie dans ConnectPlus](https://github.com/pembem22/connect-plus/blob/23e091107be88f8d02987006f3056e25f50ee7c8/app/src/main/java/me/andreww7985/connectplus/bluetooth/BluetoothProtocol.kt#L100-L105) documente la valeur reçue. Le lecteur Rust de ce dépôt est une implémentation indépendante.

## Mettre à jour ou désinstaller

- **Mettre à jour.** Extrais la nouvelle archive et lance `MettreAJour.cmd` à côté du nouvel exécutable. Tes préférences et la mémoire des appareils sont conservées.
- **Désinstaller.** Lance `Desinstaller.cmd` depuis le dossier extrait. Il ferme l’utilitaire et retire le programme installé, son entrée de démarrage et ses données locales. Tu peux ensuite effacer le dossier extrait.

## Compiler et tester

Sur Windows x64 avec Rust stable et une chaîne de compilation Windows configurée, lance ces commandes à la racine du dépôt.

```powershell
cargo test --locked
cargo build --release --locked
```

Le binaire est généré dans `target\release\BatteriesLogitech.exe` par défaut.

Pour exporter le diagnostic depuis PowerShell, exécute `.\BatteriesLogitech.exe --diagnostic diagnostic.txt` depuis le dossier contenant l’exécutable. Le fichier indique les appareils détectés, leur type, leur état et ceux qui ont une icône. Ce rapport contient des noms d’appareils personnels. Relis-le avant de le partager.

## Licence

Le code original est distribué sous [licence MIT](LICENSE). Les [dépendances tierces](THIRD-PARTY.md) conservent leurs licences respectives. Le profil de batterie de G HUB n’est pas redistribué. Ce projet est indépendant de Logitech.
