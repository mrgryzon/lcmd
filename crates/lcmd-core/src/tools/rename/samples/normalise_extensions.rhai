// Normalise extensions: .jpeg and .JPG become .jpg, .htm becomes .html, others lower case.
if ext == () {
    return; // no extension, nothing to do
}
let normal = switch ext.to_lower() {
    "jpeg" => "jpg",
    "htm" => "html",
    _ => ext.to_lower(), // anything else: just lower case
};
stem(name) + "." + normal
