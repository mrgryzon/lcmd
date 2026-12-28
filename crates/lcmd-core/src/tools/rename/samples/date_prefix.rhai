// Prefix the name with the modification date: report.pdf becomes 2026-12-10 report.pdf.
// A file without a known date keeps its name: returning () means "no change".
if modified == () {
    return;
}
// `format` writes a time with the % patterns listed in docs/SCRIPTING.md.
format(modified, "%Y-%m-%d") + " " + name
