// Number the files: photo.jpg becomes photo_001.jpg (the extension is kept).
// `index` is the 0-based position of the file in the list, `count` the number of files.
let digits = if count.to_string().len() > 3 { count.to_string().len() } else { 3 };
let number = pad_left(index + 1, digits, '0'); // 1 -> 001
// `ext` is `()` for a file without an extension.
let suffix = if ext == () { "" } else { "." + ext };
// The last expression is the new name.
stem(name) + "_" + number + suffix
