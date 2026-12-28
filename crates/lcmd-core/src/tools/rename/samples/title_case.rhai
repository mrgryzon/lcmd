// Title case: my HOLIDAY photo.JPG becomes My Holiday Photo.jpg (extension in lower case).
let title = "";
// Split the name without its extension into words and capitalise each one.
for (word, position) in stem(name).split(" ") {
    if position > 0 {
        title += " ";
    }
    if word.len() > 0 {
        title += word.sub_string(0, 1).to_upper() + word.sub_string(1, word.len()).to_lower();
    }
}
if ext == () { title } else { title + "." + ext.to_lower() }
