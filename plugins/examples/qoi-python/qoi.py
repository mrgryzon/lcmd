"""Pictures in the QOI format (https://qoiformat.org) for the viewer of lcmd.
Copy lcmd_plugin.py (plugins/python) into the folder of the plugin."""

import struct

import lcmd_plugin

# Decoding in Python is slow: larger pictures are refused.
LIMIT = 16 * 1000 * 1000


def rows(data, width, height, request):
    """The pixels of a QOI file, four bytes each, a row at a time."""
    index = [b"\0\0\0\0"] * 64
    r, g, b, a = 0, 0, 0, 255
    pixel = bytes((r, g, b, a))
    run = 0
    at = 14
    for _ in range(height):
        request.check_cancelled()
        row = bytearray()
        for _ in range(width):
            if run:
                run -= 1
            else:
                tag = data[at]
                at += 1
                if tag == 0xFE:
                    r, g, b = data[at : at + 3]
                    at += 3
                elif tag == 0xFF:
                    r, g, b, a = data[at : at + 4]
                    at += 4
                elif tag >> 6 == 0:
                    r, g, b, a = index[tag]
                elif tag >> 6 == 1:
                    r = (r + (tag >> 4 & 3) - 2) & 255
                    g = (g + (tag >> 2 & 3) - 2) & 255
                    b = (b + (tag & 3) - 2) & 255
                elif tag >> 6 == 2:
                    green = (tag & 63) - 32
                    other = data[at]
                    at += 1
                    r = (r + green - 8 + (other >> 4)) & 255
                    g = (g + green) & 255
                    b = (b + green - 8 + (other & 15)) & 255
                else:
                    run = tag & 63
                pixel = bytes((r, g, b, a))
                index[(r * 3 + g * 5 + b * 7 + a * 11) % 64] = pixel
            row += pixel
        yield bytes(row)


class Qoi(lcmd_plugin.ViewerPlugin):
    id = "org.example.qoi"
    version = "1.0"

    def picture(self, file, max_edge):
        with file.open() as source:
            # A pixel takes five bytes at most.
            data = source.read(14 + 5 * LIMIT + 8)
        if len(data) < 14 or data[:4] != b"qoif":
            raise lcmd_plugin.Error("invalid_data", "not a QOI picture")
        width, height, channels = struct.unpack(">IIB", data[4:13])
        if not 0 < width * height <= LIMIT:
            raise lcmd_plugin.Error("invalid_data", "the picture is too large")

        def pixels():
            try:
                yield from rows(data, width, height, file.request)
            except (IndexError, ValueError):
                raise lcmd_plugin.Error("invalid_data", "the picture is cut off")

        return lcmd_plugin.picture(width, height, pixels(), alpha=channels == 4)


lcmd_plugin.serve(Qoi())
