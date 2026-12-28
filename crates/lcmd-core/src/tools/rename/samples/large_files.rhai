// Mark large files: only files bigger than 1 MiB are renamed (video.mp4 becomes
// video (large).mp4); every other name stays as it is.
// `size` is () for folders, so test for that first.
if size == () || size <= 1048576 {
    return; // returning () keeps the name
}
let suffix = if ext == () { "" } else { "." + ext };
stem(name) + " (large)" + suffix
