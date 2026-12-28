// Clean up names: a:b?  *draft*  .txt becomes ab draft.txt. It removes characters that
// are awkward in file names, collapses repeated spaces, underscores and dashes, and trims.
let base = stem(name);
for bad in "\\/:*?\"<>|".chars() {
    base.replace("" + bad, ""); // delete the character
}
for separator in [" ", "_", "-"] {
    // Repeat until no double separator is left.
    while base.contains(separator + separator) {
        base.replace(separator + separator, separator);
    }
}
base.trim(); // white space at both ends
let suffix = if ext == () { "" } else { "." + ext };
base + suffix
