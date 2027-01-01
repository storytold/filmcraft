# Ajouts de ce fork

Ce document décrit les fonctionnalités ajoutées dans ce fork par rapport à FilmCraft en amont, à partir de l'état actuel de l'arbre de travail. Il ne remplace pas les docs détaillées : voir aussi [`docs/capture.md`](capture.md), [`docs/compositing.md`](compositing.md), [`docs/control-protocol.md`](control-protocol.md), [`docs/project-files.md`](project-files.md) et [`docs/performance.md`](performance.md).

## Indicateur visuel des ajouts

L'interface signale les ajouts du fork sans les confondre avec les commandes d'origine :

- les commandes, espaces de travail et panneaux ajoutés portent le badge visible **`[Fork]`** dans les menus et le menu Fenêtre ▸ Workspaces (survol : « Ajouté dans ce fork ») ;
- les panneaux ajoutés affichent la légende **Fork addition** sous leur en-tête (Fork Additions : **Overview of fork additions**) ;
- le bouton **Fork** de l'en-tête (`header.forkAdditions`), **Aide ▸ Ajouts du fork…** (`help.forkAdditions`) ou **Fenêtre ▸ Ajouts du fork** (`window.panel.ForkAdditions`) ouvrent le panneau **Ajouts du fork**, qui liste les ajouts par catégorie avec leur nombre et des badges Fork. Ses identifiants d'automatisation sont `fork.additions.count`, `fork.additions.<id>` (`premiere-projects`, `effectcraft-links`, `capture-workspace`, `capture-columns`, `capture-review`, `capture-triggers`, `layer-compositing`, `standalone-compositions`, `social-media-script`, `teleprompter`, `graphics-templates-v2`, `graphic-styles-palettes`, `graphic-panels`, `animated-captions`, `text-animations`, `animated-templates`, `transition-preview-range`, `quick-edit`, `all-panels`, `vectorcraft-stills`, `fork-overview`) ;
- la source unique de cette liste et des correspondances commandes/espaces/panneaux est `crates/ui-egui/src/fork.rs`.

## 0. Projets Premiere Pro (`.prproj`)

- **Ouvrir** : `file.open` et Fichier ▸ Ouvrir un projet… acceptent un `.prproj` ; le projet est converti en projet FilmCraft, les médias sont sondés et liés, les avertissements d'import sont renvoyés dans `report`.
- **Enregistrer** : `file.save`, `file.saveAs`, `file.saveCopy` écrivent un `.prproj` quand le chemin finit par `.prproj` ; l'enregistrement automatique du projet courant respecte ce format.
- **Export sélection** : Fichier ▸ Exporter ▸ Sélection en tant que projet Premiere… (`file.exportPremiereProject`) et `file.exportInterchange {format: "prproj"}`.
- **Écriture** : `crates/interchange/src/prproj.rs` écrit le XML `PremiereData` compressé gzip (bins, médias, sous-clips, séquences, pistes, clips, liens, transitions, marqueurs, légendes, Motion, opacité/modes de fusion, volumes audio, contrôles scalaires Lumetri, calques de texte avec leurs styles, plages de style par caractère, transformations et keyframes, et effets courants Transform, Crop, Gaussian Blur, Directional Blur, Tint, Basic 3D, Drop Shadow, Mirror, Lens Distortion, Wave Warp, Mosaic, Posterize Time, Linear Wipe, Circle, Ultra Key, Black & White). Les éléments sans équivalent (calques de forme, masques, autres effets, vitesse inversée, marqueurs de clip, couleurs personnalisées, scripts, transcriptions, compositions) sont signalés dans le rapport d'export.
- **Texte** : `crates/interchange/src/prproj_text.rs` sérialise et relit le document JSON Source Text (police, graisse, taille, couleurs et alpha, remplissage/dégradé, contours, arrière-plan, ombre, alignement, tracking, casse, souligné/barré, boîte, texte vertical, plages par caractère) ; les champs sans équivalent Premiere (dégradé, second contour, alpha, graisse, style de base des plages) sont écrits comme champs supplémentaires ignorés par Premiere. `prproj.rs` écrit les 22 paramètres `AE.ADBE Text` (position/ancre normalisées, échelle, échelle horizontale, échelle uniforme, rotation, opacité et leurs keyframes) et `prproj_extra.rs` les relit avec les calques.
- **Complément XML** : `prproj_extra.rs` relit l'opacité, le mode de fusion, les effets courants et les composants `AE.ADBE Text` dans le XML (ids connus par les `.prfpset`) car le mapping partagé de `craft-prproj` ne les porte pas ; les légendes sont lues depuis le `Document` de `craft-prproj` et les calques de texte remplacent le texte indicatif des clips graphiques.
- **Limites** : les calques de forme, les masques et les autres effets ne sont pas transportés ; le texte Source Text animé et les styles animés sont exportés avec leur première valeur (les keyframes de position, échelle, rotation, ancre et opacité sont transportées) ; les pins responsives ne sont pas exportés ; les fichiers écrits n'ont pas encore été ouverts dans Premiere pour validation (seule la valeur Normal du mode de fusion est observée dans les presets existants ; les autres numéros, la normalisation des points et la table des paramètres de texte sont déduits).

## 1. Capture d'écran (vague 1-4 du plan capture)

L'espace **Capture** a été étendu pour couvrir l'édition de prise, les overlays, les préréglages, l'audio, les exports rapides, la récupération guidée et les fondations plateforme.

### 1.1 Piste curseur éditable

- Les événements curseur enregistrés (`move`, `down`, `up`, `drag`) et les événements clavier restent stockés sur le clip de prise dans l'effet `cursor_effects`, avec zooms manuels (`ZoomEvent`) dans la même piste.
- Modes de zoom : `off`, `click`, `follow`, `action`, `manual`.
- Réglages ajoutés : `zoomActionKeys`, `cursorSmoothing`, `cursorIdleHide`, options d'affichage des touches (`keystrokeStyle`, `keystrokePosition`, `keystrokeSize`, `keystrokeOpacity`, `keystrokeShortcutsOnly`).
- Commandes : `capture.cursor.track`, `capture.cursor.remove`, `capture.cursor.move`, `capture.cursor.smooth`, `capture.cursor.idleHide`, `capture.cursor.zoom.add`, `capture.cursor.zoom.remove`.
- UI : onglet **Cursor** avec bande temporelle cliquable/glissable, suppression du marqueur sélectionné, ajout de zoom au playhead, réglages de mode/lissage/masquage.

### 1.2 Overlays de prise

- Effets vidéo intégrés (catégorie `Capture`) : `capture_privacy` (flou/mosaïque), `capture_spotlight` (rectangle/ellipse avec assombrissement), `capture_frame` (coins arrondis, marge, fond, bordure), `capture_annotations` (flèche, cadre, ellipse, texte, étape numérotée), `camera_background` (flou/remplacement du fond caméra à partir d'une matte).
- Commandes overlays : `capture.overlay.list/add/set/remove`.
- Commandes annotations : `capture.annotation.list/add/set/remove`.
- UI : onglet **Take** avec aperçu, filmstrip, poignées de déplacement/redimensionnement d'overlay, contrôles numériques, ajout de frame arrondie, ajout/édition/suppression d'annotations.

### 1.3 Trim et filmstrip

- `capture.take.trim {clip?, inSeconds, outSeconds, ripple?}` ajuste la prise en une étape d'undo, en gardant alignés les clips caméra/audio liés.
- L'onglet **Take** affiche une filmstrip cliquable (déplace le playhead) et des champs de trim.
- L'aperçu de prise rend la même image que le rendu/export (`preview_take_rgba8`).

### 1.4 Préréglages de capture

- Préréglages persistés dans les préférences de capture (nom validé, max 32).
- Commandes : `capture.presets`, `capture.preset.save`, `capture.preset.apply`, `capture.preset.remove`.
- Application/sauvegarde refusées pendant un enregistrement.

### 1.5 Marqueurs pendant la prise

- `capture.marker {label?}` met en file un marqueur horodaté pendant l'enregistrement (refusé en pause/compte à rebours/hors prise).
- Les marqueurs sont enregistrés dans le manifeste de reprise et convertis en marqueurs de séquence à l'arrêt/récupération (`start clip + temps de prise`).
- Raccourci global `marker` ajouté aux raccourcis capture.

### 1.6 Détection/suppression des pauses et édition assistée

- `sequence.detectPauses` / `sequence.removePauses` détectent les plages inactives (image quasi statique, pas d'événement curseur/clavier, audio faible) puis les suppriment en ripple sur les pistes, avec garde-fou si tout serait supprimé.
- Réglages assistés ajoutés : `assistCutPauses`, `assistPauseSeconds`, `assistDenoise`, `assistDenoiseAmount`, `assistDenoiseOn`, `assistNormalize`.
- `capture.assist` enchaîne : coupes de pauses, coupes de silences, nettoyage audio, chapitres, sous-titres, recadrage vertical.
- Nettoyage audio : `capture.audio.cleanup` applique DeNoise et/ou normalisation de loudness sur les clips audio de la prise ; `capture.audio.duckMusic` réutilise `essentialSound.generateDucking` pour les clips Musique/Ambiance qui recouvrent la prise.

### 1.7 Gabarits de mise en page et exports rapides

- Gabarits intégrés : `screen-camera-corner`, `side-by-side`, `vertical-camera`, `clean-full-screen`.
- Commandes : `capture.layouts`, `capture.layout.save`, `capture.layout.apply`, `capture.layout.remove`.
- L'application place/redimensionne les clips Screen/Camera et applique les effets de cadre en une étape d'undo.
- `capture.exportGif` lance un export GIF borné via le pipeline d'export normal (`jobs.*`).
- `capture.thumbnail` écrit une miniature PNG/JPEG et peut définir le poster frame (`setAsPoster`).

### 1.8 Récupération guidée

- `capture.recovery.inspect` lit un manifeste `.take.json` en lecture seule et décrit chaque segment (`complete`, `partial`, `unreadable`, récupérable, raison, durée/frames).
- `capture.recover` accepte `segments` (indices) et `partial` pour récupérer seulement la sélection ; les temps marqueurs/événements sont recalculés sur les segments conservés.
- UI : inspection, cases à cocher par segment, récupération sélective, confirmation avant suppression.

### 1.9 Fondations plateforme / caméra

- `crates/platform/src/capture_support.rs` expose les capacités de capture avec raison explicite quand indisponible.
- `crates/platform/src/active_app.rs` lit l'application active (macOS via AppKit/NSWorkspace) pour les déclencheurs de scène.
- `crates/platform/src/camera_matte.rs` expose l'état du backend de segmentation personne (non lié dans ce build) au lieu de faire semblant.
- `crates/engine/src/capture/layout.rs` contient le modèle/validation des gabarits.
- `crates/render/src/camera_matte.rs` applique l'effet `camera_background` à partir du sidecar `<camera>.matte` (`FCMT` v1, une matte 8 bits par frame).
- Le backend matte synthétique (`SyntheticMatte`) permet les tests headless ; le desktop installe `DesktopMatte` qui remonte la raison d'indisponibilité.
- `capture_bench` accepte `--camera-device`, `--width/--height/--fps`, `--codec`, `--matte`, `--scenes`, `--json` et n'invente pas de mesure caméra.

### 1.10 Clarté et navigation du panneau Capture

- Les six onglets de l'inspecteur sont regroupés en **Setup** (Capture, Layer, Audio, Advanced) et **Review** (Take, Cursor).
- La colonne centrale sépare le résumé de session (scène active, sortie/codec/destination, vumètres, pipeline GPU/CPU et surcharge) de la barre de transport.
- Un rappel de verrouillage s'affiche au-dessus des réglages pendant l'enregistrement ; l'onglet **Take** s'ouvre automatiquement après l'arrêt d'une prise, et sélectionner un calque ouvre l'onglet **Layer** hors enregistrement.
- L'onglet Capture est hiérarchisé par groupes Output / Timeline placement / Source, et un séparateur dupliqué de l'onglet Advanced a été retiré.
- Scènes/calques : compteurs de scènes et calques, aide au renommage/réorganisation, champ **Filter layers** avec message si aucun résultat, et survol d'un calque dans la liste qui dessine son contour dans l'aperçu.
- Tournage : ligne **Preflight** dans le résumé de session (Ready to record ou avertissements source/caméra/micro/scène vide/matte/destination), affichage des raisons de fallback pipeline et de changement de scène pendant l'enregistrement.
- Audit visuel : libellés visibles ajoutés au-dessus des champs numériques/texte du panneau Capture (propriétés de calque, trim, overlays, noms, presets, triggers), libellé **Active scene** devant le sélecteur, et pluriels corrigés (`1 scene` / `N scenes`, `1 layer` / `N layers`).
- Revue de prise : durée affichée dans l'en-tête de **Take review**, marqueur de tête de lecture sur la filmstrip, trim remonté juste après l'aperçu, section **Overlays** nommée, puis annotations, layouts, audio et exports dans un ordre guidé.
- Aperçu/manipulation : bouton **Reset view**, pan à la molette en zoom, pan borné, libellé du calque sélectionné (et état verrouillé), aides de pan/crop, curseur contextuel sur les poignées (déplacer/redimensionner/tourner/crop/pan) et **Échap** pour quitter le crop ou une sélection de région.
- Audit des onglets Audio/Advanced/Cursor : libellés **Microphone** et **Levels** dans Audio, et actions **Cursor effects settings** / **Capture settings** dans l'état vide de Cursor.

### 1.11 Déclencheurs par titre de fenêtre (macOS)

- `active_app::active_app` lit le titre de la fenêtre normale au premier plan via `CGWindowListCopyWindowInfo` (permission Enregistrement d’écran requise pour les titres) et l’expose dans `ActiveAppInfo.window_title`.
- Le moteur réévalue les triggers aussi quand le titre change dans la même application (clé application + titre) et inclut le titre dans `sceneReason`.
- L’onglet **Layer** permet de saisir application et/ou titre de fenêtre et d’ajouter un trigger combiné (`capture.scene.<id>.trigger.windowTitle`).
- Capacité `activeAppWindowTitle` ajoutée au rapport plateforme ; les autres plateformes restent explicitement non implémentées avec leur raison.

### Limites actuelles (capture)

- Segmentation personne réelle non liée dans ce build (Vision macOS / Windows / Linux) : le switch matte est refusé ou désactivé avec raison explicite.
- Capture native Windows/Linux (écran/fenêtre, audio système, caméra, observation pointeur/clavier, raccourcis globaux) non implémentée ; le chemin synthétique et les fallbacks existent.
- Les déclencheurs par titre de fenêtre fonctionnent sur macOS avec la permission Enregistrement d’écran (sans elle, seuls les triggers par application se déclenchent) ; les hôtes non macOS ne sont pas implémentés.
- Aucune mesure caméra réelle n'a été produite sur une machine sans caméra physique ; `docs/performance.md` contient la checklist à exécuter.

## 2. Composition EffectCraft autonome

En plus de la composition attachée à un clip (`Project::compositing`), le fork ajoute une **composition autonome** réutilisable.

### Modèle

- `Sequence::composition` (optionnel, `#[serde(default)]`) porte `SequenceComposition { document, background, duration, linked? }` (`linked` = `{path, stamp?, paths?}` quand la composition est liée à un fichier `.ecproj`).
- Le document est un projet EffectCraft JSON, même format que la composition de clip.
- Les anciens projets restent lisibles ; l'absence du champ signifie « séquence normale ».

### Commandes

- `composition.create` : crée une séquence de composition avec document, fond, durée, taille, cadence, piste audio optionnelle.
- `composition.open` : ouvre la timeline dédiée.
- `composition.set` : modifie nom, fond, durée (les calques couvrant toute l'ancienne durée suivent la nouvelle).
- `composition.insert` : place la composition dans une autre timeline comme clip de séquence imbriquée (trim, `sourceIn`, vitesse, plusieurs occurrences partageant le même document).
- `composition.delete` : supprime l'item et toutes ses occurrences en une étape d'undo.
- `composition.openEffectCraft {path, name?, bin?, comp?}` : ouvre un projet EffectCraft `.ecproj` comme composition liée (comp active normalisée en item 1, autres comps et médias conservés dans le document, chemins relatifs résolus puis restitués à l'écriture ; `comp` choisit une autre composition). `LinkedEffectCraftFile` mémorise les ids source (`activeComp`, `openComps`, `comps`) et l'écriture les restaure au lieu de forcer item 1 ; `composition.selectLinkedComp {item?, composition?, comp}` change de composition liée dans le même fichier et le sélecteur `compositing.linked.comp` apparaît quand il y en a plusieurs. `edit.duplicate` duplique le document mais retire le lien pour que la copie soit indépendante. `composition.reloadLinked` recharge explicitement ; `composition.unlink` détache le lien sans toucher au fichier externe.
- `compositing.*` accepte aussi `composition` / `item` pour cibler une composition ouverte.
- Lien bidirectionnel type Dynamic Link : avant chaque commande et depuis la boucle UI (0,5 s), le fichier `.ecproj` est comparé par taille/date ; une modification externe lisible est rechargée avant l'action suivante. Chaque édition FilmCraft qui modifie le document lié (calques, effets, clés, masques, trackers, contrôles exposés, réglages de composition, redimensionnement de séquence) vérifie d'abord l'empreinte, réécrit le `.ecproj` (`savedBy`, `activeComp`/`openComps` = item 1) puis enregistre la nouvelle empreinte. Un fichier externe modifié mais illisible n'est jamais écrasé : l'édition renvoie une erreur « changed on disk », un dialogue **EffectCraft Project Changed on Disk** (`linkedEffectCraftConflict`) propose **Reload from File** / **Keep FilmCraft Version** / **Decide Later** (commande `composition.resolveConflict {action: "reload"|"keepLocal"}`), et le bandeau **Linked to EffectCraft project** garde **Reload**, **Keep FilmCraft Version** (en conflit) et **Unlink** (`compositing.linked`, `compositing.linked.reload`, `compositing.linked.keepLocal`, `compositing.linked.unlink`). Un `.ecproj` déposé sur la fenêtre ou le Project panel ouvre la composition liée ; les fichiers ouverts sont mémorisés dans **File ▸ Open Recent EffectCraft** (`general.recentEffectcraftProjects`, `composition.openRecentEffectCraft.<i>`, `composition.clearRecentEffectCraft`). Révision et rendu à la demande : `LinkedEffectCraftFile::revision` mémorise le SHA-256 du fichier lu/écrit (exposé par `compositing.status`). `composition.renderLinkedFrame {item?, composition?, time?, width?, height?, quality?: "proxy"|"full", refresh?, allowLocal?, registry?, cacheDir?, timeoutMs?}` calcule une clé de cache déterministe (source, document, révision, cible, temps, taille, qualité, espace couleur, format), renvoie `source: "cache"` si le PNG existe dans `<media cache>/Linked Renders/effectcraft/<2 hex>/<clé>.png` (ou `cacheDir`), sinon interroge un pair EffectCraft enregistré dans `Documents/ArtCraft/Links/effectcraft.json` (ou `$FILMCRAFT_LINK_DIR`/`registry`) via la crate partagée `filmcraft-link` (poignée de main HMAC mutuelle `hello`/`challenge`/`auth`/`welcome`, puis une requête `render`/`cancel`/`open`/`status` en JSON par ligne sur loopback, fichiers ≤ 128 Mio, images ≤ 33,5 Mpx), vérifie clé/révision puis copie le PNG dans le cache (`source: "peer"`), et sinon retombe sur le compositeur CPU local en mettant le résultat en cache (`source: "local"`, erreur du pair rapportée ; `allowLocal:false` renvoie l'erreur). L'aperçu de composition consulte le cache proxy pour les compositions liées et le bandeau **Render linked frame** (`compositing.linked.render`) rend l'image courante et invalide l'aperçu. Types, clés de cache et transport client/serveur dans `crates/link` (`filmcraft-link`), prévus pour craft-libs. Bail d'écriture consultatif : chaque écriture FilmCraft acquiert exclusivement `<projet>.ecproj.lock` (JSON `LeaseRecord` : protocole 1, document, owner, instance, pid, `acquiredAtMs`/`expiresAtMs`, durée 30 s), vérifie l'empreinte, remplace atomiquement le fichier puis retire le verrou seulement si son jeton est toujours le sien. Un bail actif d'une autre app (ex. `effectcraft`) bloque l'écriture avec propriétaire/pid/temps restant et annule l'édition ; un bail expiré est récupéré après revérification ; un sidecar illisible ou de protocole plus récent échoue fermé. `composition.leaseStatus {item?, composition?}` expose `present`, `active`, `remainingMs`, `lease` (erreur si sidecar invalide). Les navigateurs sans création exclusive de fichier ignorent le bail ; les apps doivent respecter le même protocole pour l'exclusion mutuelle.
- Limites : `.ecprojx` XML non supporté, seule la comp active est exposée, les modifications non enregistrées dans EffectCraft restent invisibles, le bail `.ecproj.lock` est consultatif (une app qui l'ignore peut encore écrire en même temps), une seule composition active à la fois ; le serveur de lien n'existe pas encore côté EffectCraft (repli local en attendant), et hors aperçu de composition/commande dédiée les chemins de rendu/export restent locaux.

### Rendu / UI

- `seq_canvas` peint le fond de composition, rend les pistes de la séquence, puis rend le document de composition au temps de la séquence.
- L'aperçu du panneau Compositing, le moniteur Programme et l'export utilisent le même chemin.
- Double-clic / **Open Composition Timeline** ouvre la timeline dédiée et bascule vers l'espace de travail Compositing.
- L'espace de travail Compositing est découpé en panneaux : **Projet** / **Effets de composition** à gauche, **Compositing** (aperçu, outils, zoom/pan, damier, guides, brouillon) au centre, **Contrôles de composition** (sections repliables, champs numériques, actions d'effets, keyframes) à droite, **Calques** et **Timeline** en bas.
- Le panneau **Calques** expose visibilité, solo, verrouillage, duplication, mode de fusion, matte, parent et points d'entrée/sortie/départ ; le navigateur d'effets liste les 308 effets EffectCraft par catégorie et recherche. Les commandes headless incluent `compositing.layer.duplicate`, `compositing.effect.set/reset/move`, `compositing.mask.list/add/set/remove`, `compositing.key.interp` et `composition.settings`.
- **Phase 2** : masques rectangle/ellipse/plume avec édition des sommets sur l'aperçu et panneau Masques, réglages de composition dans un dialogue (fréquence, durée, fond, flou de mouvement, obturateur, zone de travail, guides, résolution), **Composition Timeline** (barres déplaçables/rognables, interrupteurs, pistes de keyframes, interpolation Linear/Hold/Easy Ease avec courbe), onglets secondaires Info (coordonnées/couleur/dimensions), Marqueurs et Historique.
- **Phase 3** : calques 3D (`threeD`), caméras, lumières (`Point`/`Spot`/`Parallel`/`Ambient`/`Environment`), calques nuls et sélecteur de vue 3D (caméra active, caméras du projet, vues orthographiques et personnalisées) ; panneau **Tracker** avec création de trackers Transform/Stabilize/Affine/Perspective/Raw, suivi par images d'aperçu vers les keyframes de points, application de la translation suivie à un calque cible et ajout de l'effet de stabilisation ; **Exposed Controls** liés aux propriétés des calques (ajout via **Expose**, édition simplifiée, renommage/suppression).
- **Phase 4** : calques **composition** et **media** référençant un autre item FilmCraft (`compositing.layer.add {kind, sourceItem}`), résolus à la volée par `NestedResolver` (`ExternalSource`) dans l'aperçu, le moniteur Programme et l'export ; sélecteur **Add project item** et bouton **Open source** dans Calques ; refus des cycles de compositions et profondeur bornée par `MAX_NEST_DEPTH`.
- **Phase 5** : poignées d'easing in/out séparées par keyframe et par dimension (`compositing.key.interp` avec `side`, `compositing.key.ease` avec `speed`/`influence`/`dimension`) exposées dans la bande d'interpolation ; tangentes Bézier par sommet et feather variable (`featherPoints`) des masques éditables dans l'API et les Contrôles ; suivi Transform/Stabilize avec options Rotation/Scale et application Position/Rotation/Scale, suivi Affine/Perspective appliqué via un effet Corner Pin keyframé (mouvement inverse pour Stabilize).
- **Phase 6** : timeline de composition plus proche d'un éditeur par calques : règle cliquable/glissable pour déplacer la tête de lecture, zoom temporel (`Zoom in`/`Zoom out`/`Fit`) et barre de défilement horizontale, marqueurs de lecture sur les barres, interrupteur Shy et **Hide shy layers**, recherche calques/propriétés, navigation keyframe précédente/suivante, champ **Stretch %** par calque (`compositing.layer.set {stretch}`) ; l'ajout d'un calque amène la Composition Timeline au premier plan et défile jusqu'à sa barre.

### Limites actuelles (composition)

- La création se fait via **New Item ▸ Composition…** (ou `composition.create`) ; l'insertion dans une autre timeline reste disponible par `composition.insert` / glisser-déposer ou commandes.
- Aplatissement en média rendu non implémenté (exporter la séquence ou une image à la place).
- L'interchange FCPXML/OTIO/EDL ne transporte pas les documents EffectCraft ; la perte doit être signalée comme pour les autres effets FilmCraft.
- Les calques de composition/média imbriqués sont résolus par l'hôte comme des images au temps source du calque (pas de `LayerSource::Comp` EffectCraft ni de surcharges par instance) ; pas de runtime d'expressions/Lottie dans ce chemin, rendu CPU.
- Restent non implémentés : le suivi de contours roto (masque), les poignées Bézier/feather draggables sur l'aperçu, un graph editor complet avec poignées draggables, la sélection multiple/copie-collage de keyframes, les tangentes de trajectoire spatiale, le time remap/gel d'image, les marqueurs de calque et la zone de travail sur la timeline, l'aplatissement en média rendu sur place, la file de rendu interne EffectCraft, l'import de médias EffectCraft et le runtime d'expressions ; pour les fichiers liés : `.ecprojx` XML et détection des modifications non enregistrées côté EffectCraft (le verrou d'écriture consultatif `.ecproj.lock` est en place côté FilmCraft).

### Documents PhotoCraft et VectorCraft dans la timeline

- `.pcraft` (PhotoCraft) s'importe comme image fixe via son composite plein format ; `.vectorcraft` et l'ancien `.drawcraft` s'importent désormais comme image fixe via leur image `preview` intégrée (PNG/JPEG, aperçu du premier artboard ; un fichier sans aperçu est refusé avec un message demandant de l'enregistrer avec Preview ou d'exporter un PNG ; le PDF intégré n'est pas rasterisé et les calques vectoriels ne sont pas éditables).
- Les deux formats sont des médias fichier ordinaires : le surveillant de médias (Settings ▸ Media ▸ Automatically refresh growing files, par défaut toutes les 60 s et au retour au premier plan, ou `media.refreshChanged`) rouvre le fichier modifié par PhotoCraft/VectorCraft et met à jour l'item, ses dimensions, son empreinte et l'image affichée sans réimport ni étape d'undo. Test de régression : `media_watch_tests::changed_photocraft_and_vectorcraft_files_refresh_in_place`.

## 3. Scripts pour médias sociaux (Social Media Script)

- Nouvel **espace de travail intégré « Social Media Script »** (`window.workspace.socialmediascript`, `dock::WORKSPACES`) : panneau Script à gauche, Program/Source au centre, Project/Media Browser et Text (Transcript/Captions/Graphics/Search), Essential Graphics et Audio Meters à droite, Timeline/Tools/meters en bas.
- Le panneau Script existant gagne un mode `ScriptMode::SocialMedia` (bascule **Social media** dans la barre d'outils, `script.setMode {mode: "lined"|"socialMedia"}`) : chaque ligne porte un rôle texte (`role`, optionnel, ≤ 64 octets) affiché à la place du label Scene et éditable par double-clic. Sélecteur `script.role` avec préréglages Hook/Intro/Chapter/Key point/B-roll/CTA/Outro/No role appliqué aux lignes sélectionnées via `script.setRole {line, endLine?, role}`.
- Import `.md`/`.markdown` (ou `script.importText {format: "markdown"}`) : titres `#` → Chapter, puces `- `/`* ` → B-roll, citations `> ` → Key point, préfixe `[Rôle]` libre, document ouvert en mode Social Media. Le `.txt` reste en mode Lined.
- Durées cibles / rythme : `ScriptDocument` porte `default_duration_seconds` (5 s par défaut) et `role_durations` par rôle ; chaque `ScriptLine` peut avoir un `target_seconds` propre (override). `script.setPacing {defaultSeconds?, roleSeconds?}` règle les défauts, `script.setLineDuration {line, endLine?, seconds|null}` règle/efface l'override d'une ligne, et `script.inspect` expose ces champs. La barre d'outils social media affiche la durée cible de la ligne (`script.lineDuration` + bouton **Use pacing default**), la cible du rôle (`script.roleDuration`), le temps total estimé (`script.runtime`) et la durée par défaut dans les réglages Script (`script.settings.defaultDuration`). Résolution : override de ligne > durée du rôle > défaut du document.
- `script.createMarkers {item, sequence?, secondsPerLine?}` crée un marqueur de timeline par ligne non vide (nom « Rôle: début de ligne », commentaire texte complet) en une seule étape d'undo ; chaque marqueur commence à la fin du précédent et couvre la durée cible de sa ligne (total renvoyé dans `totalSeconds`). `secondsPerLine` permet encore un espacement uniforme explicite.
- `script.createCaptions {item, sequence?, track?, format?, name?, replace?, secondsPerLine?}` crée ou réutilise la piste **Script Captions** et ajoute un sous-titre par ligne non vide aux timings cumulés des durées cibles, alignés sur la grille d'images de la séquence (remplace par défaut les sous-titres de cette piste, `replace:false` pour ajouter ; une seule étape d'undo). Bouton **Create captions** (`script.createCaptions`) dans la barre d'outils.
- `script.createClips {item, secondsPerLine?}` place un clip graphique texte (encadré, retour à la ligne) par ligne non vide sur la séquence active, aux mêmes timings et durées cibles (une étape d'undo, clips sélectionnés, max 1000 par appel). Bouton **Create text clips** (`script.createClips`). Ce sont des graphiques texte, pas des clips média/B-roll.
- Synchronisation sur place : les sous-titres (`Caption::script`) et clips texte (`GraphicMeta::script`) générés portent un lien `ScriptClipLink {script, line}` vers leur script et leur ligne. `script.syncGenerated {item}` met à jour sur la séquence active les sorties déjà générées en une seule étape d'undo : les sous-titres et clips existants gardent leurs IDs, texte et timings suivent les modifications/insertions/suppressions de lignes et les durées cibles, les nouvelles lignes reçoivent leurs sorties et les lignes supprimées perdent les leurs ; les réglages de sous-titres (style, speaker, settings) et le design des graphiques texte (cadre, taille, effets, autres calques, styles de caractères) sont conservés, tandis que texte et timings liés sont remplacés. Les sous-titres/clips créés manuellement (sans lien) ne sont jamais modifiés. Refus explicite sans changement si aucune sortie n'existe pour ce script sur la séquence active, si une piste concernée est verrouillée ou si le retiming chevauche un autre élément de la piste. Retourne `{sequence, captions: {updated, added, removed}, clips: {updated, added, removed, ids?}, totalSeconds}` ; bouton **Sync generated** (`script.syncGenerated`) avec compteurs dans la barre d'état.
- Téléprompteur : bouton **Teleprompter** dans la barre Script (`script.teleprompter.open`) ou commande `script.teleprompter {open?, play?, reset?, next?, prev?, follow?, fullscreen?}` ; affiche les lignes en grand, ligne courante surlignée et défilée, chrono `Elapsed / Target` (`script.teleprompter.clock`), défilement automatique au rythme cible (`followTarget`), navigation manuelle Previous/Next line, alerte d'écart (`script.teleprompter.gap`) **Ahead of target / Behind target / On target / Over target** avec le nombre de secondes, Follow target, Start/Pause, Reset, Fullscreen (maximise le panneau Script) et Close. La commande sans paramètres renvoie l'état (`open`, `playing`, `elapsedSeconds`, `totalSeconds`, `line`, `lines`, `followTarget`, `fullscreen`, `pace`, `gapSeconds`).
- Limites : rôles en texte libre sans cibles de rétention/planning, durées cibles = estimations de planification (pas de timing parole/transcription mesuré), clips générés = graphiques texte (pas de média ni de voix), sous-titres générés depuis le texte du script sans alignement parole automatique ; la synchronisation remplace texte et timings des sorties générées (les retouches manuelles de texte/timing sont écrasées) et ne relie pas les clips générés à des médias/B-roll ; téléprompteur sans suivi micro/parole ni mode miroir (la seconde fenêtre d’affichage synchronisée est disponible via `secondDisplay`).

## 3.1. Animations de texte

- Section **Animation de texte** dans Propriétés (calque texte sélectionné) : choix du preset (intégrés puis presets personnalisés), durée, délai, direction (Slide In/Out), courbe (`linear`, `easeIn`, `easeOut`, `easeInOut`), boutons **Appliquer l’animation** et **Effacer l’animation**, champ **Nom du préréglage** et boutons **Enregistrer le préréglage** / **Supprimer le préréglage** (ce dernier actif sur un preset personnalisé). Identifiants d’automatisation : `graphics.section.TextAnimation`, `graphics.animation.preset|duration|delay|direction|easing|apply|clear|presetName|savePreset|deletePreset` ; état UI `gfx_templates.animation_preset|animation_duration|animation_delay|animation_direction|animation_easing|animation_preset_name`.
- Presets personnalisés : un preset enregistré associe soit un preset intégré (`base`) à sa durée, son délai, sa direction éventuelle et sa courbe, soit des pistes de keyframes libres (`tracks`, `placement`), persistés dans `<dossier de données>/text-animation-presets.json` (format `filmcraft.text-animation-presets` v1, max 100 presets, 1 Mio, noms uniques de 1 à 100 caractères sans tenir compte de la casse ; un même nom remplace le preset existant en conservant son id ; les fichiers existants à `base` restent lisibles). Id `custom-<slug>` avec suffixe `-2`, `-3`… en cas de collision ; résolution par id ou par nom (casse-insensible) dans `apply` et `deletePreset` ; un preset basé sur un intégré applique les mêmes réglages et keyframes que celui-ci avec ses valeurs par défaut, surchargeables ponctuellement.
- Presets intégrés : **Fondu d’entrée**, **Fondu de sortie**, **Glissement d’entrée/sortie** (direction gauche/droite/haut/bas), **Apparition pop**, **Zoom avant**, **Machine à écrire** (révélation caractère par caractère avec keyframes Hold sur Source Text), **Révélation mot par mot** (même principe par mot), **Balayage lumineux** (dégradé linéaire avec position balayée +100 → −100 → +100), **Révélation par masque** (paramètre Reveal 0 → 100 % et direction gauche/droite/haut/bas sur le calque), **Pulsation néon** (contour clair + ombre lumineuse à la couleur du calque, pulsation de Shadow Blur 24 → 58 → 24 et Shadow Opacity 65 → 100 → 65), **Zoom flou d’entrée** (échelle 118 % → 100 %, flou 28 px → 0 et fondu), **Glitch** (sauts horizontaux et scintillement d’opacité en keyframes Hold), **Cascade / Vague / Rebond / Rotation par glyphe** (paramètres `glyph_anim`, `glyph_progress` animable et `glyph_stagger`, transformations locales de chaque lettre dans le moteur de texte : montée/échelle en cascade, vague verticale, rebond depuis le bas, rotation −180° → 0° autour du centre du glyphe), **Rapprochement des lettres** (tracking), **Secousse**, **Rebond d’entrée**, **Pulsation**, **Rotation d’entrée**. Les presets écrivent des keyframes éditables sur les paramètres du calque (opacité, position, échelle, rotation, tracking, texte, dégradé, révélation, flou, ombre, progression des glyphes) en une étape d’undo ; les presets Slide/Fade/Pop/... fonctionnent aussi sur un calque de forme, Typewriter/Word Reveal/Tracking et les presets par glyphe exigent un calque texte. Le masque de révélation, le flou (`blur`, rayon gaussien en pixels de calque) et les transformations par glyphe sont propres au calque : ils suivent sa rotation et son échelle ; le masque coupe remplissage, contours, fond et ombre. Les espaces ne prennent pas de place dans le décalage ; les soulignements et barrés restent statiques et il n’y a pas encore d’animation d’opacité/couleur par glyphe au-delà de Source Text et des styles de caractères.
- Modèles intégrés animés : **Tiers inférieur – Révélation**, **Titre – Révélation**, **Légende – Pop**, **Compteur – Incrémentation**, **Titre – Néon**, **Titre – Fond flou** et **Titre – Cascade** embarquent des keyframes (glissement/fondu/échelle, filet d’accent qui se dessine, rôle différé, pourcentage 0 → 100 % sur 2 s avec keyframes Hold sur Source Text, halo néon pulsé sur 5 s, fond de forme flouté qui respire et se précise, montée/échelle lettre par lettre en cascade) prêtes à l’application et modifiables dans Effect Controls. Le compteur est un modèle à 0–100 % préenregistré ; pour une autre plage, modifier ses keyframes Source Text. Le fond flou est un calque de forme flouté derrière le titre, pas un flou du média situé sous le graphique.
- Constructeur libre et édition de presets : section **Constructeur d’images clés** sous Animation de texte (paramètre, courbe de la piste, placement début/fin, durée du préréglage — 0 = fin de la dernière image clé —, lignes de keyframes temps + valeur adaptées au type — scalaire, point, couleur, texte Source Text, booléen actif/inactif, choix d’option — + courbe par image clé, boutons **Ajouter une image clé**, **Ajouter une piste**, **Modifier la piste** / **Retirer** sur chaque piste, **Enregistrer le préréglage d’images clés**). Le bouton **Charger dans le constructeur** de la section Animation de texte charge un preset à images clés sélectionné (pistes, courbes, durée, délai, placement, nom) ; le modifier puis l’enregistrer remplace le même preset en conservant son id. Un preset à images clés (preset `keyframed: true`, `basedOn: null`, `parameters: [ids]`, `tracks`) porte jusqu’à 16 pistes de 2 à 64 keyframes `{time: secondes depuis le début du preset, value: nombre | [x,y] | [r,g,b,a] | texte | booléen, easing?: ...}` (les pistes Source Text, booléennes et de choix ne portent que des clés Hold : la valeur reste figée jusqu’à la clé suivante, courbes ignorées et retirées) avec courbe optionnelle par piste (`linear`, `easeIn`, `easeOut`, `easeInOut`) et par image clé (`linear`, `easeIn`, `easeOut`, `easeInOut`, `hold` ; la courbe d’une image clé régit le segment qui la quitte, celle de la dernière image clé est sans effet ; sans courbe d’image clé, la courbe de piste garde son comportement global premier/dernier keyframe), placement `start`/`end` et durée = dernier temps de keyframe (ou `duration` explicite). L’application reporte les keyframes sur les paramètres existants du calque avec le type et les bornes du paramètre cible (refus explicite si le paramètre manque ou diffère, ex. `size` texte vs forme), met à l’échelle les temps si `duration` est surchargé ou si le clip est plus court, décale par `delay`, et un `easing` explicite à l’application remplace toutes les courbes (pistes et images clés). Les presets à images clés n’appliquent aucune bascule de style (dégradé, contour, ombre, mode glyphe) hors paramètres listés. Identifiants d’automatisation : `graphics.section.TextAnimationBuilder`, `graphics.animation.builder.parameter|easing|placement|duration|addKey|addTrack|editTrack.<i>|removeTrack.<i>|keyTime.<i>|keyValue.<i>[.x|.y|.r|.g|.b|.a]|keyCurve.<i>|removeKey.<i>|loadPreset|savePreset` ; état UI `gfx_templates.animation_builder_parameter|animation_builder_easing|animation_builder_placement|animation_builder_duration|animation_builder_keys|animation_builder_tracks`.
- Commandes : `graphics.animation.list` (presets intégrés et personnalisés avec `custom`, `basedOn`, `keyframed`, `parameters`, `tracks`, `delaySeconds`, `defaultEasing`), `graphics.animation.apply {clip?, layer?, preset, duration?, delay?, direction?, easing?}` (retourne les keyframes créées, `placement`, `keyframed`, `properties` et `animatedProperties`), `graphics.animation.clear {clip?, layer?}` (retire les keyframes du calque en gardant la valeur au playhead), `graphics.animation.savePreset {name, preset|base, duration?, delay?, direction?, easing?}` ou `{name, tracks, duration?, delay?, placement?, easing?}` (retourne `{preset, saved}`), `graphics.animation.deletePreset {name|preset|id}` (retourne `{name, deleted}`).
- Limites : une seule animation appliquée à la fois par propriété (un preset suivant remplace les keyframes des propriétés qu’il touche), le constructeur anime les paramètres scalaires, points, couleurs, booléens, choix et le texte Source Text des calques texte/forme (pas les tracés de masque ni les paramètres courbe, et les clés Source Text ne produisent pas d’interpolation caractère par caractère), et les animations par caractère/mot au-delà de la révélation Source Text et des transformations par glyphe ne sont pas implémentées.

## 3.2. Transitions : aperçus A/B et plage Début/Fin

- Dans **Contrôles d’effet** d’une transition sélectionnée, un bandeau **A/B** affiche les cartes sortante **A-roll** (`effectControls.transition.ab.a`) et entrante **B-roll** (`effectControls.transition.ab.b`). L’option **Afficher les sources réelles** (`effectControls.transition.showSources`, état UI `transition_show_sources`, désactivée par défaut) remplace les cartes par la première image de la transition dans le clip A et la dernière image de la transition dans le clip B ; sans option, les cartes restent génériques. Pour une transition vidéo, un aperçu animé (`effectControls.transition.preview`) montre la séquence à l’intérieur de la plage temporelle de la transition et le bouton **Lire la transition** (`effectControls.transition.play`, libellé **Arrêter la transition** pendant la lecture) parcourt cette plage à la durée de la transition sans déplacer la tête de lecture ; le pourcentage affiché (`effectControls.transition.previewPosition`) suit la progression d’effet après Début/Fin. Un second clic arrête la lecture sur l’image courante et une nouvelle lecture repart du début. Les transitions audio gardent les cartes A/B et les curseurs, sans image animée ni lecture sonore.
- Curseurs **Début** et **Fin** (`effectControls.transition.start`, `effectControls.transition.end` et leurs champs `.field`, également disponibles dans le popup `timeline.transitionSettings.start` / `.end`) de 0 à 100 % : Début est le pourcentage de la transition déjà effectué à sa première image, Fin le pourcentage atteint à sa dernière image (0/100 par défaut). Déplacer un curseur en maintenant **Maj** déplace les deux ensemble en conservant la largeur de la plage ; Début ne peut pas dépasser Fin et Fin ne peut pas passer sous Début. Chaque geste est une étape d’undo. L’état de lecture de l’aperçu (`transition_preview`, non sauvegardé) est propre à la transition sélectionnée et se réinitialise quand on change de transition.
- Modèle et rendu : `Transition::progress_start` / `progress_end` (pourcentages optionnels, omis du fichier projet aux valeurs par défaut pour la compatibilité rétroactive) ; `Transition::progress` remappe la progression temporelle `p` vers `Début + p × (Fin − Début)` pour tous les chemins de rendu vidéo CPU/GPU et audio, y compris les blocs de maintien de Flicker et les fondus multicaméra ; `reverse` s’applique après ce remappage. Un fichier hostile (valeurs non finies, hors bornes ou inversées) est borné/remis dans l’ordre au calcul.
- Automatisation : `sequence.setTransition {transition, progressStart?, progressEnd?, reset?}` valide des nombres 0–100 et `progressStart ≤ progressEnd` (refus sans changement ni undo sinon), conserve la plage lors d’un déplacement/redimensionnement, la réinitialise à 0/100 avec `reset: true`, et renvoie `progressStart`/`progressEnd` ; `sequence.inspect` expose `progressStart`/`progressEnd` pour chaque transition.
- Interchange : la plage passe par l’extension du modèle partagé (`ext`) quand le format la conserve ; un convertisseur qui ignore les extensions peut la perdre. Limites : l’aperçu animé est une image de la séquence complète autour de la transition (autres pistes comprises), sans lecture audio ni scrubbing dans l’image ; les transitions audio n’ont pas de lecture audible.

## 4. Fichiers principaux ajoutés/modifiés

Code (non exhaustif, zones principales) :

- Capture moteur/UI : `crates/engine/src/capture.rs`, `crates/engine/src/capture/*`, `crates/engine/src/capture_tests.rs`, `crates/ui-egui/src/panels/capture.rs`, `crates/ui-egui/tests/it/capture_ui.rs`.
- Rendu capture : `crates/render/src/cursor.rs`, `crates/render/src/capture_overlays.rs`, `crates/render/src/camera_matte.rs`, `crates/render/src/graphics.rs`.
- Projet/effets : `crates/project/src/effect.rs`, `crates/project/src/sequence.rs`.
- Plateforme : `crates/platform/src/capture_support.rs`, `crates/platform/src/active_app.rs`, `crates/platform/src/camera_matte.rs`, `crates/platform/examples/capture_bench.rs`, `apps/filmcraft/src/capture_backend.rs`.
- Compositing autonome : `crates/engine/src/compositing.rs`, `crates/render/src/lib.rs`, `crates/render/src/plan.rs`, `crates/ui-egui/src/panels/compositing.rs`, `crates/ui-egui/src/app.rs`, `crates/ui-egui/src/panels/project_views.rs`, `crates/ui-egui/tests/it/compositing_ui.rs`.
- Animations de texte : `crates/engine/src/graphic_animations.rs`, `crates/ui-egui/src/panels/graphics/animation.rs`, `crates/ui-egui/src/panels/graphics/properties.rs`, `crates/ui-egui/tests/it/graphics_templates_ui.rs`.

Documentation :

- `docs/capture.md`
- `docs/compositing.md`
- `docs/control-protocol.md`
- `docs/project-files.md`
- `docs/performance.md`
- `docs/lined-script.md`

## 5. Vérifications exécutées (dernier état connu)

Les vérifications suivantes ont été exécutées pendant ce travail (macOS) :

- `cargo test -p filmcraft-engine --lib capture_tests::` : 38/38 passés.
- `cargo test -p filmcraft-engine --lib compositing::tests::` : 15/15 passés (switches/effets, masques, timing, interpolation et easing in/out, réglages, 3D/caméras/lumières, contrôles exposés, suivi et stabilisation, calques imbriqués et refus des cycles, rotation/échelle et corner pin du tracker).
- `cargo test -p filmcraft-render --lib capture_overlays cursor:: camera_matte` : passés.
- `cargo test -p filmcraft-ui-egui --test it capture_ui::` : 11/11 passés.
- `cargo test -p filmcraft-ui-egui --test it compositing_ui::` : 11/11 passés (workspace, calques, navigateur d'effets, masques/tangentes/feather, timeline/zoom/scrub/navigation keyframes, interpolation/easing, réglages, 3D/exposés/tracker, calques de composition imbriqués et ouverture automatique de la timeline).
- `cargo test -p filmcraft-compositing --lib` : 7/7 passés (masques/tangentes/feather, rendu 3D avec vue/caméra, easing par côté, résolution des calques de composition/média imbriqués).
- `cargo test -p filmcraft-format --lib` : 60/60 passés.
- `cargo test -p filmcraft-interchange --lib` : 66/66 passés.
- `cargo test -p filmcraft-engine --lib` : 1567 passés, 0 échec, 3 ignorés.
- `cargo fmt --check` et `cargo clippy -D warnings` sur les crates modifiés : OK.

Notes :

- Les builds/tests ont été lancés avec `CARGO_INCREMENTAL=0` pour limiter l'espace disque.
- L'arbre contient aussi d'autres modifications non liées à ce résumé ; ce document ne décrit que les ajouts capture/composition cités ci-dessus.
