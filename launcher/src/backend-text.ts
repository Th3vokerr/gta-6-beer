import { getLanguage, t } from './i18n'

// The native launcher sends these formatted status strings over IPC. Localize
// known messages for display only; the diagnostic log still receives the original.
const formattedMessages: readonly [RegExp, string][] = [
  [/^Custom, up to (\d+) GB\.$/, 'Custom, up to {0} GB.'],
  [/^Custom and small \(up to (\d+) GB\)\. Shader preparation and the game can crash with 0xC0000005 \/ 0xC0000409 when it runs out\.$/, 'Custom and small (up to {0} GB). Shader preparation and the game can crash with 0xC0000005 / 0xC0000409 when it runs out.'],
  [/^(.*)\. Beer is tuned and tested on NVIDIA only; AMD cards often crash in the shader compiler\.$/, '{0}. Beer is tuned and tested on NVIDIA only; AMD cards often crash in the shader compiler.'],
  [/^(.*)\. Beer is tuned and tested on NVIDIA only\.$/, '{0}. Beer is tuned and tested on NVIDIA only.'],
  [/^Version ([\d.]+)\. Older than ([\d.]+): update for DLSS 4 \/ Frame Generation and fewer driver resets\.$/, 'Version {0}. Older than {1}: update for DLSS 4 / Frame Generation and fewer driver resets.'],
  [/^Version ([\d.]+)\.$/, 'Version {0}.'],
  [/^Matches the recommendation for (\d+) GB: (.+)\.$/, 'Matches the recommendation for {0} GB: {1}.'],
  [/^Recommended for (\d+) GB: (.+)\.$/, 'Recommended for {0} GB: {1}.'],
  [/^Missing: (.+)\. Re-copy your game dump\.$/, 'Missing: {0}. Re-copy your game dump.'],
  [/^Game Assertion \(0x80000003\): (.+) in your game folder is damaged \(Beer read broken data from it just before the stop\)\. Re-copy that file from your game source\.$/, 'Game Assertion (0x80000003): {0} in your game folder is damaged (Beer read broken data from it just before the stop). Re-copy that file from your game source.'],
  [/^(.+) running: it can swap triggers and bumpers or send each button twice\. Close it while playing \(Beer reads Xbox, PlayStation and most pads directly\)\.$/, '{0} running: it can swap triggers and bumpers or send each button twice. Close it while playing (Beer reads Xbox, PlayStation and most pads directly).'],
  [/^(.+) running: its overlay can crash Frame Generation or cost frames\. Close it if you have problems\.$/, '{0} running: its overlay can crash Frame Generation or cost frames. Close it if you have problems.'],
  [/\b(\d+) GB RAM: 16 GB or more is needed; keep the pagefile System Managed and close other apps\./, '{0} GB RAM: 16 GB or more is needed; keep the pagefile System Managed and close other apps.'],
  [/\b(\d+) GB RAM\./, '{0} GB RAM.'],
  [/Only (\d+) GB free on the shader cache drive: keep at least 20 GB free\.$/, 'Only {0} GB free on the shader cache drive: keep at least 20 GB free.'],
  [/\b(\d+) GB free on the shader cache drive\.$/, '{0} GB free on the shader cache drive.'],
  [/^Fetching checksums for v([^\s]+)…$/, 'Fetching checksums for v{0}…'],
  [/^Downloading Beer v([^\s]+)…$/, 'Downloading Beer v{0}…'],
  [/^Installing Beer v([^\s]+)…$/, 'Installing Beer v{0}…'],
  [/^Updated to v([^\s]+) — restarting Beer…$/, 'Updated to v{0} — restarting Beer…'],
  [/^Checking Beer v([^\s]+)…$/, 'Checking Beer v{0}…'],
  [/^Keeping Beer v([^\s]+)…$/, 'Keeping Beer v{0}…'],
  [/^Switched to v([^\s]+) — restarting Beer…$/, 'Switched to v{0} — restarting Beer…'],
  [/^beer-win64\.zip of this version is damaged: its SHA-256 does not match SHA256SUMS\.txt$/, 'beer-win64.zip of this version is damaged: its SHA-256 does not match SHA256SUMS.txt'],
  [/^Verifying (.+)$/, 'Verifying {0}'],
  [/^System managed, but only ([\d.]+) GB free on (.+?) — Windows needs ~20 GB free to grow the pagefile or the game can crash with os error 1455\.$/, "System managed, but only {0} GB free on {1} — Windows needs ~20 GB free to grow the pagefile or the game can crash with os error 1455."],
  [/^Custom and small \(up to (\d+) GB; commit limit ~(\d+) GB\)\. The game and shader compiler can crash with os error 1455 \/ 0xC0000409 when commit runs out\.$/, "Custom and small (up to {0} GB; commit limit ~{1} GB). The game and shader compiler can crash with os error 1455 / 0xC0000409 when commit runs out."],
  [/^Found (\d+) foreign file\(s\) in shader-replace \(another build's shader pack, detected via \.shader-pack-version\)\. Foreign shader packs use a different layout and cause missing pipelines \/ a black 3D world\.$/, "Found {0} foreign file(s) in shader-replace (another build's shader pack, detected via .shader-pack-version). Foreign shader packs use a different layout and cause missing pipelines / a black 3D world."],
  [/^Found (\d+) unrecognized file\(s\) in shader-replace \((\d+) foreign \.dxil\)\. Mixing shader packs from other builds causes missing pipelines and a black 3D world\.$/, "Found {0} unrecognized file(s) in shader-replace ({1} foreign .dxil). Mixing shader packs from other builds causes missing pipelines and a black 3D world."],
  [/^Found (\d+) unrecognized extra file\(s\) in shader-replace\. Clean them so only Beer's shipped shaders remain\.$/, "Found {0} unrecognized extra file(s) in shader-replace. Clean them so only Beer's shipped shaders remain."],
  [/^Clean \((\d+) Beer shader files, no foreign shader packs\)\.$/, "Clean ({0} Beer shader files, no foreign shader packs)."],
  [/^(\d+) shader files are damaged or from another Beer version\. Extract the shader-replace folder from beer-win64\.zip into Beer's folder again and let it replace the files\.$/, "{0} shader files are damaged or from another Beer version. Extract the shader-replace folder from beer-win64.zip into Beer's folder again and let it replace the files."],
  [/^Removed (\d+) foreign file\(s\) from shader-replace\. Run Prepare Shaders once if needed\.$/, "Removed {0} foreign file(s) from shader-replace. Run Prepare Shaders once if needed."],
  [/^Downloading (.+)$/, "Downloading {0}"],
  [/^SHA-256 mismatch: (.+) does not match a file for (.+)$/, "SHA-256 mismatch: {0} does not match a file for {1}"],
  [/^SHA-256 mismatch for (.+)\. Expected (.+), received (.+)$/, "SHA-256 mismatch for {0}. Expected {1}, received {2}"],
  [/^Select an existing \.(ini|dll) file$/, 'Select an existing .{0} file'],
  [/^Imported (\d+) save files\./, 'Imported {0} save files.'],
  [/^Exported (\d+) save files to (.+)\.$/, 'Exported {0} save files to {1}.'],
  [/^No story saves in (.+)\. Choose a backup made with Export saves, or a zip of a saves folder\.$/, 'No story saves in {0}. Choose a backup made with Export saves, or a zip of a saves folder.'],
  [/ Your previous Beer saves were kept in (.+)\.$/, ' Your previous Beer saves were kept in {0}.'],
  [/^Backed up (\d+) story saves\.$/, 'Backed up {0} story saves.'],
  [/^Restored (\d+) story saves\. The saves they replaced are kept as a backup\.$/, 'Restored {0} story saves. The saves they replaced are kept as a backup.'],
  [/^Could not download (.+)\. HTTP error (\d+)\.$/, 'Could not download {0}. HTTP error {1}.'],
  [/^Could not download (.+)\. Connection timed out\.$/, 'Could not download {0}. Connection timed out.'],
  [/^Could not download (.+)\. Certificate verification failed\.$/, 'Could not download {0}. Certificate verification failed.'],
  [/^Could not download (.+)\. DNS lookup failed\.$/, 'Could not download {0}. DNS lookup failed.'],
  [/^Could not download (.+)\. Connection failed\.$/, 'Could not download {0}. Connection failed.'],
  [/^Could not download (.+)\. Network request failed\.$/, 'Could not download {0}. Network request failed.'],
]

/** Fixed backend texts (setup checks and errors) that the catalogs translate. */
export const knownBackendMessages: readonly string[] = [
  'Texture tables (texpack.bin)',
  'Found and verified.',
  'A texpack.bin was found but it is not the right file.',
  "Not found. Beer needs it to read the game's textures; it is not included with Beer.",
  'Locate texpack.bin',
  'This is not the texture tables file: texpack.bin is 77982 bytes with a known checksum, and this file does not match.',
  'Choose beer.exe first, so texpack.bin can be saved beside it',
  'There are no story saves to export yet.',
  'Choose a place outside the saves folder for the backup.',
  'Close the game before exporting saves.',
  'TrueKeys is on but not installed in the game folder. Reinstall it, or turn it off.',
  'Close the game before changing TrueKeys.',
  'The trainer menu is on but its files are missing. Restore them, or turn it off.',
  "The trainer's files are not in Beer's folder. Extract beer-trainer.zip into the folder that has beer-launcher.exe (it adds a folder named trainer), then turn the trainer on again.",
  'Changing the trainer keys from the launcher is not supported yet. Change them in game with F4 for now.',
  'Close the game before changing the trainer.',
  'Trainer menu files are in place.',
  'Choose the data folder first.',
  'The licenses folder is not beside the launcher. Extract the full release zip again.',
  'The TrueKeys download does not match its published SHA-256, so it was not used.',
  'An update is in progress',
  'That is the game itself (game_scarlett_master.exe). Select beer.exe instead.',
  'That is the launcher itself (beer-launcher.exe). Select beer.exe instead.',
  'Close the game before backing up saves.',
  'Close the game before restoring saves.',
  'There are no saves to back up yet.',
  'That save backup no longer exists.',
  'That save backup holds no story saves.',
  'That save backup changed while it was copied. Please try again.',
  'A backup was made at the same moment. Please try again.',
]

export function backendText(source: string): string {
  if (getLanguage() === 'en') return source
  if (/^Could not read a valid header from .*\. Check the game folder and verify the executable\.$/.test(source)) {
    return t('Check the game folder and verify the executable.')
  }
  let text = t(source)
  for (const [pattern, template] of formattedMessages) {
    text = text.replace(pattern, (_full, ...args: unknown[]) => {
      const values = args.slice(0, -2).map(String)
      if (template.startsWith('Recommended for ') || template.startsWith('Matches the recommendation ')) {
        values[1] = t(values[1])
      }
      return t(template, ...values)
    })
  }
  return text
}
