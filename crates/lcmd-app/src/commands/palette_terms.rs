//! Search terms of the command palette: synonyms with which a command is
//! found besides its title ("settings", "config" and "options" find
//! Preferences).
//!
//! Two sources feed [`terms_for`]:
//!
//! - [`KEYWORDS`]: one translatable message per command, a list of terms
//!   separated by semicolons (like the `Keywords` of a desktop entry), with the
//!   names the command has in other programs. The translated list and the
//!   English one are both used, so English terms keep working in every
//!   language.
//! - [`GROUPS`]: groups of interchangeable words (folder, directory, dir). Each
//!   word of an English title that is in a group adds the rest of the group as
//!   terms, so a new command is found by common synonyms before anybody has
//!   written keywords for it.
//!
//! Everything here is pure; the palette lowercases and keeps the result for the
//! whole time it is open.

use lcmd_core::nc_;

use crate::i18n::pgettext;

/// Message context of the keyword lists.
const CONTEXT: &str = "command search terms";

/// Search terms of every command, by command id: one message with the terms
/// separated by semicolons. A test checks that each command is listed.
pub const KEYWORDS: &[(&str, &str)] = &[
    // Translators: search terms of the command "Copy" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "file.copy",
        nc_!(
            "command search terms",
            "cp;duplicate;clone;copy files;copy to other panel;f5"
        ),
    ),
    // Translators: search terms of the command "Copy with options" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "file.copy-options",
        nc_!(
            "command search terms",
            "copy dialog;copy box;copy to;copy as;copy filtered;verify copy"
        ),
    ),
    // Translators: search terms of the command "Copy here" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "file.copy-here",
        nc_!(
            "command search terms",
            "duplicate;clone;copy in same folder;copy under new name;save a copy;shift f5"
        ),
    ),
    // Translators: search terms of the command "Move" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "file.move",
        nc_!(
            "command search terms",
            "mv;transfer;relocate;cut and paste;move files;f6"
        ),
    ),
    // Translators: search terms of the command "Move with options" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "file.move-options",
        nc_!(
            "command search terms",
            "move dialog;move box;move to;move as;move filtered;rename and move"
        ),
    ),
    // Translators: search terms of the command "Rename" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "file.rename",
        nc_!("command search terms", "mv;change name;rename file;f2;ren"),
    ),
    // Translators: search terms of the command "Multi-rename" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "file.multi-rename",
        nc_!(
            "command search terms",
            "batch rename;bulk rename;mass rename;rename many;rename files;renamer"
        ),
    ),
    // Translators: search terms of the command "Undo last multi-rename" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "file.multi-rename-undo",
        nc_!(
            "command search terms",
            "revert rename;undo batch rename;undo bulk rename"
        ),
    ),
    // Translators: search terms of the command "New folder" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "file.mkdir",
        nc_!(
            "command search terms",
            "mkdir;create directory;make directory;add folder;new directory;md;f7"
        ),
    ),
    // Translators: search terms of the command "New file…" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "file.new",
        nc_!(
            "command search terms",
            "touch;create file;make file;add file;new document;empty file"
        ),
    ),
    // Translators: search terms of the command "New disk image…" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "file.new-disk-image",
        nc_!(
            "command search terms",
            "floppy;diskette;fdd;create image;format;img;fat12;virtual floppy"
        ),
    ),
    // Translators: search terms of the command "Create link…" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "file.link",
        nc_!(
            "command search terms",
            "symlink;symbolic link;hard link;shortcut;ln;junction;alias"
        ),
    ),
    // Translators: search terms of the command "Delete" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "file.delete",
        nc_!(
            "command search terms",
            "remove;erase;rm;del;trash;recycle;bin;move to trash;f8"
        ),
    ),
    // Translators: search terms of the command "Delete permanently" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "file.delete-permanent",
        nc_!(
            "command search terms",
            "remove permanently;erase;shred;wipe;rm;shift delete;delete forever"
        ),
    ),
    // Translators: search terms of the command "Restore" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "file.restore",
        nc_!(
            "command search terms",
            "undelete;recover;put back;restore from trash"
        ),
    ),
    // Translators: search terms of the command "Empty trash" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "file.empty-trash",
        nc_!(
            "command search terms",
            "clear trash;empty recycle bin;empty bin;purge trash"
        ),
    ),
    // Translators: search terms of the command "Copy to clipboard" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "clipboard.copy",
        nc_!("command search terms", "copy;ctrl c;clipboard copy"),
    ),
    // Translators: search terms of the command "Cut to clipboard" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "clipboard.cut",
        nc_!("command search terms", "cut;ctrl x;clipboard cut"),
    ),
    // Translators: search terms of the command "Paste" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "clipboard.paste",
        nc_!(
            "command search terms",
            "ctrl v;insert from clipboard;clipboard paste"
        ),
    ),
    // Translators: search terms of the command "Copy names" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "clipboard.copy-names",
        nc_!(
            "command search terms",
            "copy file names;copy filenames;names to clipboard"
        ),
    ),
    // Translators: search terms of the command "Copy full paths" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "clipboard.copy-paths",
        nc_!(
            "command search terms",
            "copy path;path to clipboard;copy absolute path;copy location"
        ),
    ),
    // Translators: search terms of the command "Copy file list…" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "clipboard.copy-file-list",
        nc_!(
            "command search terms",
            "export list;directory listing;copy listing;list of files;csv;file names with sizes"
        ),
    ),
    // Translators: search terms of the command "Save file list…" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "selection.save-file-list",
        nc_!(
            "command search terms",
            "export list;directory listing;save listing;list of files;csv;tsv;inventory;dir to file"
        ),
    ),
    // Translators: search terms of the command "Open" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "nav.open",
        nc_!("command search terms", "launch;run;start;enter;execute"),
    ),
    // Translators: search terms of the command "Open as document" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "file.open-as-document",
        nc_!(
            "command search terms",
            "open with default application;open file;launch;do not run"
        ),
    ),
    // Translators: search terms of the command "Browse inside" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "file.browse-inside",
        nc_!(
            "command search terms",
            "open as archive;open as folder;enter archive;disk image;iso;self-extracting;unpack view"
        ),
    ),
    // Translators: search terms of the command "View" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "file.view",
        nc_!(
            "command search terms",
            "preview;read;show file;viewer;look;pager;f3"
        ),
    ),
    // Translators: search terms of the command "Edit" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "file.edit",
        nc_!(
            "command search terms",
            "editor;modify;change file;open in editor;f4"
        ),
    ),
    // Translators: search terms of the command "Open with other application…" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "file.open-with",
        nc_!(
            "command search terms",
            "open with;choose application;default application;associate;open in"
        ),
    ),
    // Translators: search terms of the command "Properties" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "file.properties",
        nc_!(
            "command search terms",
            "info;details;attributes;permissions;get info;file info;chmod;chown;metadata"
        ),
    ),
    // Translators: search terms of the command "Edit comment" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "file.comment",
        nc_!(
            "command search terms",
            "note;description;annotation;descript.ion;file comment;remark"
        ),
    ),
    // Translators: search terms of the command "Show context menu" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "panel.context-menu",
        nc_!(
            "command search terms",
            "right click;popup menu;menu key;actions menu"
        ),
    ),
    // Translators: search terms of the command "System menu" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "panel.system-menu",
        nc_!(
            "command search terms",
            "windows menu;explorer menu;shell menu;right click;context menu;show more options"
        ),
    ),
    // Translators: search terms of the command "Pack archive" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "file.pack",
        nc_!(
            "command search terms",
            "compress;zip;archive;tar;7z;add to archive;create archive;make archive"
        ),
    ),
    // Translators: search terms of the command "Unpack archive" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "file.unpack",
        nc_!(
            "command search terms",
            "extract;unzip;decompress;uncompress;untar;extract here;open archive"
        ),
    ),
    // Translators: search terms of the command "Test archive" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "file.test-archive",
        nc_!(
            "command search terms",
            "check archive;verify archive;integrity;validate archive"
        ),
    ),
    // Translators: search terms of the command "Split file…" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "file.split",
        nc_!(
            "command search terms",
            "cut file into parts;break up file;divide file;chunks"
        ),
    ),
    // Translators: search terms of the command "Combine files…" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "file.combine",
        nc_!(
            "command search terms",
            "join files;merge files;concatenate;cat;glue;join parts"
        ),
    ),
    // Translators: search terms of the command "Encode file…" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "file.encode",
        nc_!(
            "command search terms",
            "base64;uuencode;uue;xxencode;xxe;yenc;mime;email attachment;eml;encode as text"
        ),
    ),
    // Translators: search terms of the command "Decode file…" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "file.decode",
        nc_!(
            "command search terms",
            "base64;uudecode;uue;xxe;yenc;mime;extract attachments;eml;save attachments"
        ),
    ),
    // Translators: search terms of the command "Create checksum file…" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "file.checksum-create",
        nc_!(
            "command search terms",
            "hash;md5;sha1;sha256;sha512;crc;digest;sfv;generate checksum"
        ),
    ),
    // Translators: search terms of the command "Verify checksum file…" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "file.checksum-verify",
        nc_!(
            "command search terms",
            "check hash;check checksum;md5;sha256;validate checksum;integrity;sfv"
        ),
    ),
    // Translators: search terms of the command "Back" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "nav.back",
        nc_!(
            "command search terms",
            "previous;history back;go back;undo navigation"
        ),
    ),
    // Translators: search terms of the command "Forward" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "nav.forward",
        nc_!(
            "command search terms",
            "next;history forward;go forward;redo navigation"
        ),
    ),
    // Translators: search terms of the command "Parent folder" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "nav.up",
        nc_!(
            "command search terms",
            "up;go up;parent directory;cd ..;one level up;dotdot"
        ),
    ),
    // Translators: search terms of the command "Home folder" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "nav.home",
        nc_!(
            "command search terms",
            "home;home directory;cd ~;user folder;profile"
        ),
    ),
    // Translators: search terms of the command "Root folder" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "nav.root",
        nc_!(
            "command search terms",
            "root;root directory;cd /;filesystem root;top"
        ),
    ),
    // Translators: search terms of the command "Open as administrator" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "nav.open-as-administrator",
        nc_!(
            "command search terms",
            "sudo;root;elevate;admin;superuser;privileges;uac;run as administrator"
        ),
    ),
    // Translators: search terms of the command "Open without administrator rights" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "nav.leave-administrator",
        nc_!(
            "command search terms",
            "leave administrator;drop privileges;exit sudo;normal user;leave elevated"
        ),
    ),
    // Translators: search terms of the command "Trash" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "nav.trash",
        nc_!(
            "command search terms",
            "recycle bin;bin;deleted files;wastebasket;rubbish"
        ),
    ),
    // Translators: search terms of the command "Refresh" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "panel.refresh",
        nc_!("command search terms", "reload;update;rescan;reread;f5"),
    ),
    // Translators: search terms of the command "Edit path" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "nav.edit-path",
        nc_!(
            "command search terms",
            "address bar;location bar;type path;go to path;go to folder;goto;cd;change directory;ctrl l"
        ),
    ),
    // Translators: search terms of the command "Connect to server…" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "network.connect",
        nc_!(
            "command search terms",
            "network;ftp;sftp;ssh;smb;webdav;nfs;remote;cloud;s3;mount server;open location"
        ),
    ),
    // Translators: search terms of the command "Manage network locations…" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "network.locations",
        nc_!(
            "command search terms",
            "saved servers;bookmarks;remote places;connections;ftp;sftp;smb;network drives"
        ),
    ),
    // Translators: search terms of the command "Unmount drive" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "drive.unmount",
        nc_!(
            "command search terms",
            "umount;eject;disconnect;remove drive;safely remove;detach"
        ),
    ),
    // Translators: search terms of the command "Eject drive" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "drive.eject",
        nc_!(
            "command search terms",
            "unmount;safely remove;remove media;disconnect;detach;open tray"
        ),
    ),
    // Translators: search terms of the command "New tab" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "panel.new-tab",
        nc_!(
            "command search terms",
            "open tab;add tab;duplicate tab;create tab;ctrl t"
        ),
    ),
    // Translators: search terms of the command "Close tab" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "panel.close-tab",
        nc_!(
            "command search terms",
            "remove tab;exit tab;ctrl w;shut tab"
        ),
    ),
    // Translators: search terms of the command "Reopen tab" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "panel.reopen-tab",
        nc_!(
            "command search terms",
            "restore tab;undo close tab;reopen closed tab;bring back tab"
        ),
    ),
    // Translators: search terms of the command "Lock tab" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "panel.lock-tab",
        nc_!(
            "command search terms",
            "pin tab;fix tab;keep tab;protect tab;unlock tab;padlock"
        ),
    ),
    // Translators: search terms of the command "Lock tab, allow folder changes" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "panel.lock-tab-roaming",
        nc_!(
            "command search terms",
            "pin tab;return to folder;home folder tab;locked tab;unlock tab;padlock"
        ),
    ),
    // Translators: search terms of the command "Move tab to new window" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "panel.move-tab-new-window",
        nc_!(
            "command search terms",
            "detach tab;tab to window;tear off tab;open tab in new window;separate window"
        ),
    ),
    // Translators: search terms of the command "Move tab to other window" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "panel.move-tab-other-window",
        nc_!(
            "command search terms",
            "send tab to window;tab to second window;transfer tab;another window"
        ),
    ),
    // Translators: search terms of the command "Swap panels" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "panel.swap",
        nc_!(
            "command search terms",
            "exchange panels;switch panels;flip panels;swap sides;left right"
        ),
    ),
    // Translators: search terms of the command "Target equals source" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "panel.target-source",
        nc_!(
            "command search terms",
            "same folder;mirror panel;other panel same;sync panels;equalize panels;set target"
        ),
    ),
    // Translators: search terms of the command "Filter" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "panel.filter",
        nc_!(
            "command search terms",
            "narrow;mask;show only;limit;wildcard;pattern"
        ),
    ),
    // Translators: search terms of the command "Quick filter" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "panel.quick-search",
        nc_!(
            "command search terms",
            "quick search;find as you type;type to find;incremental search;search in folder;ctrl s"
        ),
    ),
    // Translators: search terms of the command "Clear filter" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "panel.clear-filter",
        nc_!(
            "command search terms",
            "reset filter;remove filter;show all;unfilter;cancel filter"
        ),
    ),
    // Translators: search terms of the command "Branch view" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "panel.branch-view",
        nc_!(
            "command search terms",
            "flat view;recursive;all files;subfolders;flatten;show subdirectories;deep view"
        ),
    ),
    // Translators: search terms of the command "Leave results view" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "panel.leave-results",
        nc_!(
            "command search terms",
            "close results;exit search results;back to folder;leave search;exit flat view"
        ),
    ),
    // Translators: search terms of the command "Select all" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "selection.all",
        nc_!(
            "command search terms",
            "mark all;highlight all;ctrl a;choose all;tag all"
        ),
    ),
    // Translators: search terms of the command "Clear selection" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "selection.clear",
        nc_!(
            "command search terms",
            "deselect;unselect all;unmark;mark none;select none;unselect"
        ),
    ),
    // Translators: search terms of the command "Invert selection" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "selection.invert",
        nc_!(
            "command search terms",
            "reverse selection;toggle selection;flip marks;mark inverse;opposite"
        ),
    ),
    // Translators: search terms of the command "Calculate folder sizes" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "selection.calc-folder-sizes",
        nc_!(
            "command search terms",
            "directory size;folder size;du;space used;how big;measure;disk usage;size of folders"
        ),
    ),
    // Translators: search terms of the command "Select by mask" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "selection.mark-mask",
        nc_!(
            "command search terms",
            "select pattern;mark by pattern;wildcard select;select group;glob;select files;mark group;plus key"
        ),
    ),
    // Translators: search terms of the command "Unselect by mask" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "selection.unmark-mask",
        nc_!(
            "command search terms",
            "deselect pattern;unmark by pattern;unselect group;remove from selection;minus key"
        ),
    ),
    // Translators: search terms of the command "Mark all but the first in each group" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "mark.duplicates-but-first",
        nc_!(
            "command search terms",
            "select duplicates;keep first;dedupe;duplicate files;remove duplicates;mark extras"
        ),
    ),
    // Translators: search terms of the command "Mark all but the newest in each group" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "mark.duplicates-but-newest",
        nc_!(
            "command search terms",
            "select duplicates;keep newest;dedupe;duplicate files;remove duplicates;keep latest"
        ),
    ),
    // Translators: search terms of the command "Search files" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "file.search",
        nc_!(
            "command search terms",
            "find;locate;grep;search;look for files;find files;search text;search content;alt f7"
        ),
    ),
    // Translators: search terms of the command "Find duplicates" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "file.find-duplicates",
        nc_!(
            "command search terms",
            "duplicate files;dedupe;same files;identical files;find copies;fdupes"
        ),
    ),
    // Translators: search terms of the command "Synchronize folders" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "file.synchronize",
        nc_!(
            "command search terms",
            "sync;mirror;rsync;backup;compare and copy;synchronise folders;sync folders;synchronize directories"
        ),
    ),
    // Translators: search terms of the command "Disk usage" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "file.disk-usage",
        nc_!(
            "command search terms",
            "du;space;size analysis;treemap;what takes space;free space;ncdu;storage;disk space"
        ),
    ),
    // Translators: search terms of the command "Compare by content" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "file.compare",
        nc_!(
            "command search terms",
            "diff;compare files;compare;difference;byte compare;cmp;file difference"
        ),
    ),
    // Translators: search terms of the command "Compare folders" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "panel.compare-dirs",
        nc_!(
            "command search terms",
            "diff folders;compare folders;compare panels;differences;mark differences;compare dirs;compare directories"
        ),
    ),
    // Translators: search terms of the command "Focus command line" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "panel.focus-command-line",
        nc_!(
            "command search terms",
            "command prompt;shell input;type command;go to command line;console input"
        ),
    ),
    // Translators: search terms of the command "Insert name into command line" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "panel.insert-name",
        nc_!(
            "command search terms",
            "paste name;file name to command line;copy name to prompt;add name"
        ),
    ),
    // Translators: search terms of the command "Insert full path into command line" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "panel.insert-path",
        nc_!(
            "command search terms",
            "paste path;path to command line;copy path to prompt;add path"
        ),
    ),
    // Translators: search terms of the command "Command line" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "show.command-line",
        nc_!(
            "command search terms",
            "command prompt;shell input;console;cmd;toggle command line;show prompt;show command line;hide command line"
        ),
    ),
    // Translators: search terms of the command "Terminal" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "panel.toggle-terminal",
        nc_!(
            "command search terms",
            "console;shell;command prompt;cmd;bash;powershell;tty;xterm;command line;toggle terminal;show terminal;hide terminal"
        ),
    ),
    // Translators: search terms of the command "Shell (full size)" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "panel.toggle-shell",
        nc_!(
            "command search terms",
            "terminal;console;full screen terminal;maximize terminal;bash;powershell;command prompt;toggle shell;show shell"
        ),
    ),
    // Translators: search terms of the command "Brief view" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "panel.view-brief",
        nc_!(
            "command search terms",
            "list;short;compact;columns;list view;names only"
        ),
    ),
    // Translators: search terms of the command "Full view" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "panel.view-full",
        nc_!(
            "command search terms",
            "details;detail view;table;long list;size date;columns;report"
        ),
    ),
    // Translators: search terms of the command "Thumbnails" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "panel.view-thumbnails",
        nc_!(
            "command search terms",
            "icons;grid;pictures;images;preview;gallery;icon view;large icons"
        ),
    ),
    // Translators: search terms of the command "Larger thumbnails" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "panel.thumbnails-larger",
        nc_!(
            "command search terms",
            "zoom in;bigger;increase;enlarge;icon size;preview size;thumbnail size;ctrl plus"
        ),
    ),
    // Translators: search terms of the command "Smaller thumbnails" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "panel.thumbnails-smaller",
        nc_!(
            "command search terms",
            "zoom out;decrease;shrink;icon size;preview size;thumbnail size;ctrl minus"
        ),
    ),
    // Translators: search terms of the command "Default thumbnail size" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "panel.thumbnails-reset",
        nc_!(
            "command search terms",
            "reset zoom;original size;normal size;icon size;preview size;thumbnail size;ctrl slash"
        ),
    ),
    // Translators: search terms of the command "Miller columns" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "panel.view-miller",
        nc_!(
            "command search terms",
            "column view;cascade;finder columns;tree columns;hierarchy"
        ),
    ),
    // Translators: search terms of the command "Custom view" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "panel.view-custom",
        nc_!(
            "command search terms",
            "custom columns;template;my view;user view"
        ),
    ),
    // Translators: search terms of the command "Quick view" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "panel.quick-view",
        nc_!(
            "command search terms",
            "preview;peek;quick look;preview pane;spacebar preview;ctrl q;side preview;toggle quick view;show quick view;hide quick view"
        ),
    ),
    // Translators: search terms of the command "Sort by name" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "panel.sort-name",
        nc_!(
            "command search terms",
            "order by name;alphabetical;sort;arrange;ordering;a to z"
        ),
    ),
    // Translators: search terms of the command "Sort by extension" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "panel.sort-ext",
        nc_!(
            "command search terms",
            "order by type;sort by type;file type;suffix;sort;arrange;ordering"
        ),
    ),
    // Translators: search terms of the command "Sort by size" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "panel.sort-size",
        nc_!(
            "command search terms",
            "order by size;largest;smallest;biggest;sort;arrange;ordering"
        ),
    ),
    // Translators: search terms of the command "Sort by date" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "panel.sort-date",
        nc_!(
            "command search terms",
            "order by date;newest;oldest;modified;time;sort by time;sort;arrange;ordering"
        ),
    ),
    // Translators: search terms of the command "Hidden files" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "panel.toggle-hidden",
        nc_!(
            "command search terms",
            "dotfiles;show hidden;hide hidden;invisible;system files;ctrl h;dot files;toggle hidden files"
        ),
    ),
    // Translators: search terms of the command "Toolbar" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "show.toolbar",
        nc_!(
            "command search terms",
            "tool bar;buttons bar;show toolbar;hide toolbar;icons bar;toggle toolbar"
        ),
    ),
    // Translators: search terms of the command "Function-key bar" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "show.button-bar",
        nc_!(
            "command search terms",
            "f keys;function keys;button bar;fkeys;bottom bar;key bar;hide buttons;toggle function keys;show function keys;hide function keys"
        ),
    ),
    // Translators: search terms of the command "Status bars" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "show.status-bars",
        nc_!(
            "command search terms",
            "status line;footer;statusbar;info bar;show status;hide status;toggle status bar"
        ),
    ),
    // Translators: search terms of the command "Tab bars" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "show.tab-bars",
        nc_!(
            "command search terms",
            "tabs;show tabs;hide tabs;tab strip;tab row;toggle tab bar"
        ),
    ),
    // Translators: search terms of the command "Show only left" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "show.only-left",
        nc_!(
            "command search terms",
            "left panel only;single panel;hide right panel;one panel;maximize left"
        ),
    ),
    // Translators: search terms of the command "Show only right" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "show.only-right",
        nc_!(
            "command search terms",
            "right panel only;single panel;hide left panel;one panel;maximize right"
        ),
    ),
    // Translators: search terms of the command "Automatic layout" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "show.layout-auto",
        nc_!(
            "command search terms",
            "auto orientation;adaptive layout;panels side by side or stacked;layout;orientation"
        ),
    ),
    // Translators: search terms of the command "Horizontal layout" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "show.layout-horizontal",
        nc_!(
            "command search terms",
            "side by side;left right;panels beside;layout;orientation;columns"
        ),
    ),
    // Translators: search terms of the command "Vertical layout" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "show.layout-vertical",
        nc_!(
            "command search terms",
            "stacked;top bottom;panels above;layout;orientation;rows"
        ),
    ),
    // Translators: search terms of the command "Menu" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "show.main-menu",
        nc_!(
            "command search terms",
            "main menu;hamburger;menu bar;f9;application menu"
        ),
    ),
    // Translators: search terms of the command "Command palette" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "app.command-palette",
        nc_!(
            "command search terms",
            "actions;run command;all commands;find command;ctrl shift p"
        ),
    ),
    // Translators: search terms of the command "Show background jobs" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "app.show-jobs",
        nc_!(
            "command search terms",
            "queue;job queue;progress;operations;transfers;tasks;copy progress;downloads"
        ),
    ),
    // Translators: search terms of the command "Show last problems" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "app.show-problems",
        nc_!(
            "command search terms",
            "errors;failed;failures;job report;details;skipped files;log;what went wrong"
        ),
    ),
    // Translators: search terms of the command "New window" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "app.new-window",
        nc_!(
            "command search terms",
            "second window;another window;open window;duplicate window;ctrl n"
        ),
    ),
    // Translators: search terms of the command "Quit lcmd" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "app.quit",
        nc_!(
            "command search terms",
            "exit;close lcmd;close all windows;end program"
        ),
    ),
    // Translators: search terms of the command "Help (opens in browser)" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "help.contents",
        nc_!(
            "command search terms",
            "manual;documentation;docs;guide;f1;how to;support"
        ),
    ),
    // Translators: search terms of the command "Keyboard shortcuts" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "help.shortcuts",
        nc_!(
            "command search terms",
            "hotkeys;keybindings;key bindings;cheat sheet;keys;accelerators;key map;shortcut list"
        ),
    ),
    // Translators: search terms of the command "Preferences" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "help.preferences",
        nc_!(
            "command search terms",
            "settings;options;configuration;config;setup;customize;configure;properties;tweaks;ctrl comma"
        ),
    ),
    // Translators: search terms of the command "Add skin…" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "app.add-skin",
        nc_!(
            "command search terms",
            "install skin;import skin;theme;add theme;appearance;look"
        ),
    ),
    // Translators: search terms of the command "Remove skin…" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "app.remove-skin",
        nc_!(
            "command search terms",
            "delete skin;uninstall skin;remove theme;delete theme;appearance;look"
        ),
    ),
    // Translators: search terms of the command "Open log folder" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "help.diagnostics-folder",
        nc_!(
            "command search terms",
            "diagnostics;diagnostic log;logs;crash;crash dumps;minidump;troubleshooting;bug report;debug"
        ),
    ),
    // Translators: search terms of the command "Quick tour" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "help.tour",
        nc_!(
            "command search terms",
            "introduction;tutorial;getting started;first steps;welcome;walkthrough;onboarding"
        ),
    ),
    // Translators: search terms of the command "Check for updates…" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "help.check-updates",
        nc_!(
            "command search terms",
            "update;upgrade;new version;latest release;download"
        ),
    ),
    // Translators: search terms of the command "Donate with GitHub Sponsors" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "help.donate-github",
        nc_!(
            "command search terms",
            "support;sponsor;donation;contribute;money;tip;coffee"
        ),
    ),
    // Translators: search terms of the command "Donate with Ko-fi" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "help.donate-ko-fi",
        nc_!(
            "command search terms",
            "support;sponsor;donation;contribute;money;tip;coffee"
        ),
    ),
    // Translators: search terms of the command "About lcmd" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "help.about",
        nc_!(
            "command search terms",
            "version;credits;licence;license;info;about this application;release"
        ),
    ),
    // Translators: search terms of the command "Undo" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "edit.undo",
        nc_!(
            "command search terms",
            "revert;take back;undo operation;ctrl z;rollback"
        ),
    ),
    // Translators: search terms of the command "Forget archive passwords" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "archive.forget-passwords",
        nc_!(
            "command search terms",
            "clear passwords;remove passwords;forget password;reset archive password;lock archives"
        ),
    ),
    // Translators: search terms of the command "Left places" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "nav.places-left",
        nc_!(
            "command search terms",
            "drives left;bookmarks left;volumes left;devices left;mounts left;go to left;places;drive list;favorites;favourites"
        ),
    ),
    // Translators: search terms of the command "Right places" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "nav.places-right",
        nc_!(
            "command search terms",
            "drives right;bookmarks right;volumes right;devices right;mounts right;go to right;places;drive list;favorites;favourites"
        ),
    ),
    // Translators: search terms of the command "Places in active panel" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "nav.places-active",
        nc_!(
            "command search terms",
            "drives;bookmarks;volumes;devices;mounts;go to;places;drive list;current panel;favorites;favourites"
        ),
    ),
    // Translators: search terms of the command "Cancel loading" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "nav.cancel-loading",
        nc_!(
            "command search terms",
            "stop;abort;stop reading;cancel listing;interrupt"
        ),
    ),
    // Translators: search terms of the command "Add bookmark" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "nav.bookmark-add",
        nc_!(
            "command search terms",
            "favourite;favorite;bookmark this folder;save location;hotlist;star;pin folder;add to favorites"
        ),
    ),
    // Translators: search terms of the command "Show only active panel" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "show.single-panel",
        nc_!(
            "command search terms",
            "single panel;one panel;hide other panel;maximize panel;zoom panel;full width;toggle single panel"
        ),
    ),
    // Translators: search terms of the command "Rename in Multi-rename" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "rename.run",
        nc_!(
            "command search terms",
            "multi rename;apply rename;rename all;start renaming"
        ),
    ),
    // Translators: search terms of the command "Go to the name mask in Multi-rename" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "rename.focus-name",
        nc_!(
            "command search terms",
            "name mask;pattern;template;rename name"
        ),
    ),
    // Translators: search terms of the command "Go to the extension mask in Multi-rename" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "rename.focus-extension",
        nc_!(
            "command search terms",
            "extension mask;suffix;rename extension"
        ),
    ),
    // Translators: search terms of the command "Go to the search field in Multi-rename" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "rename.focus-search",
        nc_!(
            "command search terms",
            "search field;find text;search and replace"
        ),
    ),
    // Translators: search terms of the command "Go to the replace field in Multi-rename" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "rename.focus-replace",
        nc_!(
            "command search terms",
            "replace field;replacement;substitute"
        ),
    ),
    // Translators: search terms of the command "Go to the items in Multi-rename" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "rename.focus-list",
        nc_!("command search terms", "preview;item list;new names"),
    ),
    // Translators: search terms of the command "Show the Multi-rename presets" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "rename.presets",
        nc_!(
            "command search terms",
            "preset;saved masks;load settings;save settings"
        ),
    ),
    // Translators: search terms of the command "Show the Multi-rename counter" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "rename.counter",
        nc_!(
            "command search terms",
            "counter;numbering;sequence;start and step"
        ),
    ),
    // Translators: search terms of the command "Show the Multi-rename options" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "rename.options",
        nc_!(
            "command search terms",
            "case;upper case;lower case;rename options"
        ),
    ),
    // Translators: search terms of the command "Choose which items Multi-rename lists" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "rename.filter",
        nc_!(
            "command search terms",
            "show problems;show changes;filter preview"
        ),
    ),
    // Translators: search terms of the command "Switch between steps and script in Multi-rename" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "rename.script-page",
        nc_!("command search terms", "script;rhai;expression;steps page"),
    ),
    // Translators: search terms of the command "Add a Multi-rename step" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "rename.add-step",
        nc_!("command search terms", "new step;pipeline;another rule"),
    ),
    // Translators: search terms of the command "Duplicate the Multi-rename step" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "rename.duplicate-step",
        nc_!("command search terms", "copy step;clone step"),
    ),
    // Translators: search terms of the command "Remove the Multi-rename step" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "rename.remove-step",
        nc_!("command search terms", "delete step;drop step"),
    ),
    // Translators: search terms of the command "Move the Multi-rename step up" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "rename.step-up",
        nc_!("command search terms", "earlier step;reorder steps"),
    ),
    // Translators: search terms of the command "Move the Multi-rename step down" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "rename.step-down",
        nc_!("command search terms", "later step;reorder steps"),
    ),
    // Translators: search terms of the command "Go to the next Multi-rename step" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "rename.next-step",
        nc_!("command search terms", "following step;switch step"),
    ),
    // Translators: search terms of the command "Go to the previous Multi-rename step" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "rename.previous-step",
        nc_!("command search terms", "preceding step;switch step"),
    ),
    // Translators: search terms of the command "Move the item up in Multi-rename" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "rename.item-up",
        nc_!("command search terms", "move up;order items;counter order"),
    ),
    // Translators: search terms of the command "Move the item down in Multi-rename" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "rename.item-down",
        nc_!(
            "command search terms",
            "move down;order items;counter order"
        ),
    ),
    // Translators: search terms of the command "Undo the rename in Multi-rename" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "rename.undo-batch",
        nc_!(
            "command search terms",
            "undo rename;revert names;restore names"
        ),
    ),
    // Translators: search terms of the command "Show what Multi-rename renamed" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "rename.results",
        nc_!("command search terms", "rename results;report;log"),
    ),
    // Translators: search terms of the command "Full screen in viewer" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "viewer.full-screen",
        nc_!(
            "command search terms",
            "fullscreen;full screen image;slideshow;presentation mode;picture viewer"
        ),
    ),
    // Translators: search terms of the command "Next file in viewer" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "viewer.next-file",
        nc_!(
            "command search terms",
            "next file;next in viewer;following file;next image;slideshow;lister next"
        ),
    ),
    // Translators: search terms of the command "Previous file in viewer" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "viewer.previous-file",
        nc_!(
            "command search terms",
            "previous file;previous in viewer;preceding file;previous image;back in viewer;lister previous"
        ),
    ),
    // Translators: search terms of the command "Go to the file name in search" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "search.focus-name",
        nc_!(
            "command search terms",
            "name field;file name;search name;focus name;find by name"
        ),
    ),
    // Translators: search terms of the command "Go to the text in search" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "search.focus-text",
        nc_!(
            "command search terms",
            "text field;containing text;search text;focus text;find in files;grep"
        ),
    ),
    // Translators: search terms of the command "Go to the folder in search" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "search.focus-folder",
        nc_!(
            "command search terms",
            "folder field;search folder;where to search;focus folder;search path"
        ),
    ),
    // Translators: search terms of the command "Show the search filters" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "search.filters",
        nc_!(
            "command search terms",
            "filters;search options;size filter;date filter;attributes;more options"
        ),
    ),
    // Translators: search terms of the command "Filter the search results" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "search.filter-results",
        nc_!(
            "command search terms",
            "filter results;narrow results;type to filter;search within results;refine"
        ),
    ),
    // Translators: search terms of the command "Compare the folders in Synchronize" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "sync.run-compare",
        nc_!(
            "command search terms",
            "compare folders;compare directories;refresh comparison;compare again"
        ),
    ),
    // Translators: search terms of the command "Run the synchronization in Synchronize" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "sync.synchronize",
        nc_!(
            "command search terms",
            "synchronize;run sync;apply changes;mirror"
        ),
    ),
    // Translators: search terms of the command "Swap the folders in Synchronize" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "sync.swap",
        nc_!(
            "command search terms",
            "swap folders;exchange sides;reverse direction"
        ),
    ),
    // Translators: search terms of the command "Go to the left folder in Synchronize" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "sync.focus-left",
        nc_!(
            "command search terms",
            "left folder;left path;source folder"
        ),
    ),
    // Translators: search terms of the command "Go to the right folder in Synchronize" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "sync.focus-right",
        nc_!(
            "command search terms",
            "right folder;right path;target folder"
        ),
    ),
    // Translators: search terms of the command "Show the synchronize options" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "sync.options",
        nc_!(
            "command search terms",
            "sync options;compare by;mask;tolerance;recursive"
        ),
    ),
    // Translators: search terms of the command "Choose which results Synchronize shows" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "sync.show-filter",
        nc_!(
            "command search terms",
            "show only;status filter;only different;only left"
        ),
    ),
    // Translators: search terms of the command "Filter the synchronize results by name" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "sync.filter-results",
        nc_!(
            "command search terms",
            "filter list;find in results;type to filter"
        ),
    ),
    // Translators: search terms of the command "Change the planned action in Synchronize" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "sync.cycle-action",
        nc_!(
            "command search terms",
            "change direction;cycle action;toggle action"
        ),
    ),
    // Translators: search terms of the command "Plan copying to the right in Synchronize" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "sync.copy-right",
        nc_!(
            "command search terms",
            "copy to right;direction right;left to right"
        ),
    ),
    // Translators: search terms of the command "Plan copying to the left in Synchronize" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "sync.copy-left",
        nc_!(
            "command search terms",
            "copy to left;direction left;right to left"
        ),
    ),
    // Translators: search terms of the command "Plan deleting on the left in Synchronize" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "sync.delete-left",
        nc_!("command search terms", "delete left side;remove on left"),
    ),
    // Translators: search terms of the command "Plan deleting on the right in Synchronize" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "sync.delete-right",
        nc_!("command search terms", "delete right side;remove on right"),
    ),
    // Translators: search terms of the command "Skip the selected rows in Synchronize" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "sync.skip",
        nc_!("command search terms", "skip;ignore row;do nothing"),
    ),
    // Translators: search terms of the command "Restore the default action in Synchronize" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "sync.default-action",
        nc_!(
            "command search terms",
            "default action;reset action;suggested action"
        ),
    ),
    // Translators: search terms of the command "Select all synchronize results" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "sync.select-all",
        nc_!("command search terms", "select all results;mark all"),
    ),
    // Translators: search terms of the command "Unselect all synchronize results" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "sync.select-none",
        nc_!(
            "command search terms",
            "select none;clear selection;unmark all"
        ),
    ),
    // Translators: search terms of the command "Invert the selection of synchronize results" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "sync.invert",
        nc_!("command search terms", "invert selection;reverse selection"),
    ),
    // Translators: search terms of the command "Copy the paths of synchronize results" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "sync.copy-path",
        nc_!(
            "command search terms",
            "copy path;copy file names;clipboard"
        ),
    ),
    // Translators: search terms of the command "Toggle formatted view in viewer" in the command palette, separated by semicolons. Translate them and add the words people of your language use for it (including its names in other programs); keep it a list.
    (
        "viewer.toggle-formatted",
        nc_!(
            "command search terms",
            "formatted view;pretty print;beautify;indent;reformat;format json;format xml;prettify"
        ),
    ),
];

/// Groups of words that mean the same in a command title.
pub const GROUPS: &[&[&str]] = &[
    &["folder", "directory", "dir"],
    &["folders", "directories", "directory"],
    &["file", "document"],
    &["delete", "remove", "erase"],
    &[
        "settings",
        "preferences",
        "options",
        "configuration",
        "config",
        "setup",
    ],
    &["open", "launch"],
    &["show", "view", "display"],
    &["copy", "duplicate"],
    &["new", "create", "add", "make"],
    &["close", "exit"],
    &["search", "find", "locate"],
    &["hidden", "invisible", "dotfiles"],
    &["terminal", "console", "shell", "prompt"],
    &["pack", "compress", "zip"],
    &["unpack", "extract", "unzip"],
    &["refresh", "reload", "update"],
    &["select", "mark", "choose"],
    &["unselect", "deselect", "unmark"],
    &["sort", "order", "arrange"],
    &["panel", "pane"],
    &["bookmark", "favorite", "favourite"],
    &["compare", "diff"],
    &["synchronize", "sync"],
    &["checksum", "hash", "digest"],
    &["undo", "revert"],
    &["trash", "recycle"],
    &["paste", "insert"],
    &["rename", "retitle"],
    &["properties", "attributes", "details"],
];

/// The messages of the keyword list of command `id`, if it has one.
#[must_use]
pub fn keywords_msgid(id: &str) -> Option<&'static str> {
    KEYWORDS
        .iter()
        .find(|(known, _)| *known == id)
        .map(|(_, msgid)| *msgid)
}

/// Split a list of terms separated by semicolons into trimmed, lowercase,
/// non-empty terms.
#[must_use]
pub fn parse_terms(list: &str) -> Vec<String> {
    list.split(';')
        .map(|term| term.trim().to_lowercase())
        .filter(|term| !term.is_empty())
        .collect()
}

fn words(text: &str) -> impl Iterator<Item = String> + '_ {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_lowercase)
}

/// Synonyms of the words of an English `title`, from [`GROUPS`], without the
/// words the title already has. The "options" of "… with options" are those of
/// the action, not the program's settings, and add none.
#[must_use]
pub fn expand_title(title: &str) -> Vec<String> {
    let title_words: Vec<String> = words(title).collect();
    let mut terms: Vec<String> = Vec::new();
    let mut previous = "";
    for word in &title_words {
        let of_the_action = previous == "with" && word == "options";
        previous = word;
        if of_the_action {
            continue;
        }
        for group in GROUPS.iter().filter(|group| group.contains(&word.as_str())) {
            for synonym in *group {
                let synonym = (*synonym).to_owned();
                if !title_words.contains(&synonym) && !terms.contains(&synonym) {
                    terms.push(synonym);
                }
            }
        }
    }
    terms
}

/// All search terms of the command `id` whose English title is
/// `english_title`: the translated list, the English list and the synonyms of
/// the title words, lowercase, without duplicates.
#[must_use]
pub fn terms_for(id: &str, english_title: &str) -> Vec<String> {
    let mut terms = Vec::new();
    if let Some(msgid) = keywords_msgid(id) {
        terms.extend(parse_terms(&pgettext(CONTEXT, msgid)));
        terms.extend(parse_terms(msgid));
    }
    terms.extend(expand_title(english_title));
    let mut seen = std::collections::HashSet::new();
    terms.retain(|term| seen.insert(term.clone()));
    terms
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::command_surfaces::{COMMANDS, registry};

    #[test]
    fn every_command_has_a_keyword_list() {
        for spec in registry().iter() {
            let msgid = keywords_msgid(&spec.id);
            assert!(msgid.is_some(), "{} has no search terms", spec.id);
            assert!(
                !parse_terms(msgid.unwrap_or_default()).is_empty(),
                "{}",
                spec.id
            );
        }
        for command in COMMANDS {
            assert!(keywords_msgid(command.id).is_some(), "{}", command.id);
        }
    }

    #[test]
    fn keyword_table_has_no_unknown_or_duplicate_ids() {
        // The commands that are offered on Windows only.
        crate::command_surfaces::offer_update_check_for_test();
        crate::command_surfaces::offer_system_menu_for_test();
        let known: Vec<String> = registry().iter().map(|spec| spec.id.clone()).collect();
        let mut seen = std::collections::HashSet::new();
        for (id, msgid) in KEYWORDS {
            assert!(
                known.iter().any(|k| k == id) || *id == "show.single-panel",
                "{id}"
            );
            assert!(seen.insert(*id), "duplicate {id}");
            assert!(
                !msgid.trim_end().ends_with(';') && !msgid.contains(";;"),
                "{id}"
            );
            assert!(
                msgid.split(';').all(|term| term.trim() == term),
                "{id}: spaces"
            );
        }
    }

    #[test]
    fn terms_are_split_trimmed_and_lowercased() {
        assert_eq!(
            parse_terms(" Settings; Options ;;CONFIG;"),
            ["settings", "options", "config"]
        );
        assert_eq!(parse_terms("  ; "), Vec::<String>::new());
    }

    #[test]
    fn a_command_with_options_is_not_found_as_the_settings() {
        for title in ["Copy with options", "Move with options"] {
            let terms = expand_title(title);
            assert!(
                !terms.iter().any(|term| term == "settings"),
                "{title}: {terms:?}"
            );
        }
        assert!(expand_title("Search options").contains(&"settings".to_owned()));
    }

    #[test]
    fn title_words_expand_to_their_group() {
        let terms = expand_title("New folder");
        for expected in ["directory", "dir", "create", "add", "make"] {
            assert!(
                terms.iter().any(|t| t == expected),
                "{expected} in {terms:?}"
            );
        }
        assert!(!terms.iter().any(|t| t == "folder" || t == "new"));
        assert_eq!(expand_title("Zebra"), Vec::<String>::new());
    }

    #[test]
    fn directory_finds_the_folder_commands() {
        for (id, title) in [
            ("file.synchronize", "Synchronize folders"),
            ("panel.compare-dirs", "Compare folders"),
        ] {
            let terms = terms_for(id, title);
            for query in ["directory", "directories"] {
                assert!(
                    terms
                        .iter()
                        .any(|term| term.split(' ').any(|word| word == query)),
                    "{query} finds {id}: {terms:?}"
                );
            }
        }
        assert!(
            terms_for("file.synchronize", "Synchronize folders")
                .contains(&"synchronize directories".to_owned())
        );
    }

    #[test]
    fn expansion_is_case_insensitive_and_without_duplicates() {
        let terms = expand_title("Delete permanently");
        assert!(terms.iter().any(|t| t == "remove"));
        let mut sorted = terms.clone();
        sorted.sort();
        sorted.dedup();
        assert_eq!(sorted.len(), terms.len());
    }

    #[test]
    fn terms_combine_keywords_and_synonyms() {
        let terms = terms_for("help.preferences", "Preferences");
        for expected in ["settings", "config", "options", "setup"] {
            assert!(terms.iter().any(|t| t == expected), "{expected}");
        }
        let terms = terms_for("file.mkdir", "New folder");
        for expected in ["mkdir", "make directory", "directory"] {
            assert!(terms.iter().any(|t| t == expected), "{expected}");
        }
        assert_eq!(terms_for("unknown.command", "Zebra"), Vec::<String>::new());
    }

    #[test]
    fn commands_are_found_by_the_names_people_use() {
        use crate::palette_match::{Item, rank_with};

        let items: Vec<Item> = registry()
            .iter()
            .map(|spec| {
                Item::new(&spec.id, &spec.title, &spec.category)
                    .with_terms(terms_for(&spec.id, &spec.title), &spec.title)
            })
            .collect();
        let mut missed = Vec::new();
        for (query, id) in [
            ("toggle terminal", "panel.toggle-terminal"),
            ("show terminal", "panel.toggle-terminal"),
            ("hide terminal", "panel.toggle-terminal"),
            ("toggle shell", "panel.toggle-shell"),
            ("toggle command line", "show.command-line"),
            ("hide command line", "show.command-line"),
            ("hidden files", "panel.toggle-hidden"),
            ("toggle hidden files", "panel.toggle-hidden"),
            ("show hidden files", "panel.toggle-hidden"),
            ("toggle toolbar", "show.toolbar"),
            ("toggle function keys", "show.button-bar"),
            ("toggle status bar", "show.status-bars"),
            ("toggle tab bar", "show.tab-bars"),
            ("toggle quick view", "panel.quick-view"),
            ("unzip", "file.unpack"),
            ("extract", "file.unpack"),
            ("zip", "file.pack"),
            ("compress", "file.pack"),
            ("options", "help.preferences"),
            ("preferences", "help.preferences"),
            ("permissions", "file.properties"),
            ("chmod", "file.properties"),
            ("favorites", "nav.places-active"),
            ("favourites", "nav.places-active"),
            ("add favorite", "nav.bookmark-add"),
            ("bookmarks", "nav.places-active"),
        ] {
            let first: Vec<&str> = rank_with(query, &items, &[], true)
                .iter()
                .take(5)
                .map(|hit| items[hit.index].id.as_str())
                .collect();
            if !first.contains(&id) {
                missed.push(format!("{query:?} -> {id}, found {first:?}"));
            }
        }
        assert!(missed.is_empty(), "{}", missed.join("\n"));
    }
}
