// Swap artist and title: Artist - Title.mp3 becomes Title - Artist.mp3.
// A name without " - " (or with several) keeps its name.
let parts = stem(name).split(" - ");
if parts.len() != 2 {
    return;
}
let suffix = if ext == () { "" } else { "." + ext };
parts[1] + " - " + parts[0] + suffix
