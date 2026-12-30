#!/usr/bin/env python3
"""A sample plugin for lcmd: smaller copies of pictures. It shows a form before
a command, a settings page and the refresh of folders (docs/PLUGINS.md). Needs
lcmd 1.0.0-beta.3, Pillow and lcmd_plugin.py next to it.

This file is part of lcmd (GPL-3.0-or-later).
"""

import io
import os
import secrets
import warnings

import lcmd_plugin

# What Pillow may open. Other formats it knows (EPS among them, which runs
# Ghostscript) are not for pictures from strangers.
READ = ("JPEG", "PNG", "WEBP", "GIF", "BMP", "TIFF")
# The choices of "Format" besides "same", with their ending.
WRITE = {"JPEG": ".jpg", "PNG": ".png", "WEBP": ".webp"}
# XMP, IPTC and Photoshop data, which may stand among the tags of EXIF.
NOT_EXIF = (700, 33723, 34377)
NEEDS_PILLOW = (
    "This needs the Python library Pillow. Install python3-pil (Debian, Ubuntu), "
    "python3-pillow (Fedora) or python-pillow (Arch), or on Windows run "
    '"py -m pip install Pillow".'
)


class Skip(Exception):
    """Why one picture is left out."""


def pillow():
    """Imports Pillow only when it is needed: without it the plugin still starts and
    can say what is missing."""
    try:
        from PIL import Image, ImageOps
    except ImportError:
        raise lcmd_plugin.Error("unsupported", NEEDS_PILLOW) from None
    # Pillow only warns about a picture above its limit of pixels, up to twice
    # that: here it is refused. Never raise or remove the limit.
    warnings.simplefilter("error", Image.DecompressionBombWarning)
    return Image, ImageOps


def fields(folder, quality):
    return [
        {"key": "edge", "type": "number", "label": "Longest side (pixels)",
         "default": 1600, "min": 16, "max": 20000, "required": True},
        {"key": "format", "type": "choice", "label": "Format", "default": "same",
         "choices": [{"value": "same", "label": "Same as before"},
                     {"value": "JPEG", "label": "JPEG"},
                     {"value": "PNG", "label": "PNG"},
                     {"value": "WEBP", "label": "WebP"}]},
        {"key": "quality", "type": "number", "label": "Quality", "default": quality,
         "min": 1, "max": 100, "show_if": {"field": "format", "is": ["same", "JPEG", "WEBP"]}},
        {"key": "target", "type": "text", "browse": "folder", "label": "Save in",
         "default": folder, "required": True},
        {"key": "replace", "type": "bool", "label": "Replace files with the same name"},
    ]


def unusable(folder):
    """What is wrong with the folder to save in, or None; makes it when missing."""
    if not os.path.isabs(folder):
        return "Enter the whole path of a folder."
    test = os.path.join(folder, ".resize-%s.tmp" % secrets.token_hex(8))
    try:
        os.makedirs(folder, exist_ok=True)
        with open(test, "xb"):
            pass
        os.remove(test)
    except OSError as error:
        return "This folder cannot be written to: %s." % (error.strerror or error)
    return None


def same_file(path, others):
    return os.path.exists(path) and any(
        os.path.exists(other) and os.path.samefile(path, other) for other in others
    )


def smaller(path, answers, keep_data):
    """(the bytes of the smaller picture, its ending)."""
    Image, ImageOps = pillow()
    try:
        with Image.open(path, formats=READ) as image:
            if getattr(image, "is_animated", False):
                raise Skip("it is animated")
            wanted = answers["format"]
            written = image.format if wanted == "same" else wanted
            ending = os.path.splitext(path)[1] if wanted == "same" else WRITE[wanted]
            options = {}
            if "icc_profile" in image.info:
                options["icc_profile"] = image.info["icc_profile"]
            # Turned as the camera says, as the data that says so may be left out.
            picture = ImageOps.exif_transpose(image)
            if keep_data and image.format in WRITE and written in WRITE:
                exif = picture.getexif()
                for tag in NOT_EXIF:
                    exif.pop(tag, None)
                if exif:
                    options["exif"] = exif.tobytes()
            if picture.mode in ("1", "P"):
                picture = picture.convert("RGBA")
            edge = answers["edge"]
            picture.thumbnail((edge, edge))  # Never larger than it was.
            if written == "JPEG":
                picture = opaque(Image, picture)
            elif written != "TIFF" and picture.mode == "CMYK":
                picture = picture.convert("RGB")
                options.pop("icc_profile", None)
            if written in ("JPEG", "WEBP"):
                options["quality"] = answers["quality"]
            data = io.BytesIO()
            bare(Image, picture).save(data, written, **options)
            return data.getvalue(), ending
    except (Image.DecompressionBombError, Image.DecompressionBombWarning):
        raise Skip("it has too many pixels") from None
    except (OSError, ValueError, SyntaxError, MemoryError) as error:
        raise Skip("it cannot be read or converted (%s)" % type(error).__name__) from None


def bare(Image, picture):
    """A new picture with the pixels of `picture` and nothing else. Pillow writes
    what it finds with a picture, such as comments and XMP, so only what goes
    into the copy on purpose is passed to save()."""
    copy = Image.frombytes(picture.mode, picture.size, picture.tobytes())
    if "transparency" in picture.info:
        copy.info["transparency"] = picture.info["transparency"]
    return copy


def opaque(Image, picture):
    """`picture` as JPEG can have it: what is transparent becomes white."""
    if "A" in picture.getbands() or "transparency" in picture.info:
        picture = picture.convert("RGBA")
        white = Image.new("RGB", picture.size, "white")
        white.paste(picture, mask=picture.getchannel("A"))
        return white
    return picture if picture.mode in ("RGB", "L", "CMYK") else picture.convert("RGB")


def save(path, data, replace):
    """Writes the whole file or nothing. Without `replace` an existing file, or a
    link, under this name is never touched."""
    if replace:
        folder = os.path.dirname(path)
        written = os.path.join(folder, ".resize-%s.tmp" % secrets.token_hex(8))
    else:
        written = path
    try:
        file = open(written, "xb")
    except FileExistsError:
        raise Skip("a file with this name exists") from None
    try:
        with file:
            file.write(data)
        if replace:
            os.replace(written, path)
    except BaseException:
        os.remove(written)
        raise


class Resize(lcmd_plugin.CommandPlugin):
    id = "org.example.resize"  # as in plugin.toml
    version = "1.0"

    def run(self, command):
        if "forms" not in command.request.features:
            raise lcmd_plugin.Error("unsupported", "Resizing pictures needs lcmd 1.0.0-beta.3 or newer.")
        pillow()  # Say what is missing before the user fills in the form.
        answers = self.ask(command)
        keep_data = command.request.settings.get("keep_data", False)
        target, replace = answers["target"], answers["replace"]
        inputs = [item.path for item in command.items]
        written, skipped = [], []
        for number, item in enumerate(command.items):
            command.request.check_cancelled()
            command.request.progress(number, len(inputs), item.name)
            try:
                data, ending = smaller(item.path, answers, keep_data)
                path = os.path.join(target, os.path.splitext(item.name)[0] + ending)
                # Also with "replace": never a result of this run, nor another
                # picture that is still to be read.
                if same_file(path, written + inputs[number + 1:] + inputs[:number]):
                    raise Skip("it would replace another of these pictures")
                save(path, data, replace)
                written.append(path)
            except Skip as reason:
                skipped.append("%s: %s" % (item.name, reason))
            except OSError as error:
                skipped.append("%s: %s" % (item.name, error.strerror or error))
        # The new pictures, and the folder to save in itself when it is new.
        folders = [target]
        if "path" in command.folder and command.folder["path"] != target:
            folders.append(command.folder["path"])
        result = {
            "message": "Pictures resized: %d, left out: %d" % (len(written), len(skipped)),
            "refresh": [{"path": folder} for folder in folders],
        }
        if skipped:
            result["text"] = "Left out:\n" + "\n".join(skipped)
        return result

    def ask(self, command):
        """Shows the form until the folder to save in can be used."""
        folder = command.folder.get("path") or os.path.dirname(command.items[0].path)
        quality = command.request.settings.get("quality", 85)
        form = fields(os.path.join(folder, "small"), quality)
        # Not the last answers: the folder follows the pictures, the quality the
        # settings, and replacing is off until it is asked for.
        values = {"target": os.path.join(folder, "small"), "quality": quality, "replace": False}
        errors = None
        while True:
            answers = command.request.form(
                "resize", form, text="Pictures: %d" % len(command.items), ok="Resize",
                values=values, errors=errors,
            )
            problem = unusable(answers["target"])
            if problem is None:
                return dict(answers, quality=answers.get("quality", quality))
            values, errors = answers, {"target": problem}


if __name__ == "__main__":
    lcmd_plugin.serve(Resize())
