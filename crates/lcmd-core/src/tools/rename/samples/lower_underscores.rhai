// Lower case with underscores: My Holiday Photo.JPG becomes my_holiday_photo.jpg.
let result = name.to_lower();
// `replace` changes the string it is called on and returns nothing.
result.replace(" ", "_");
result
