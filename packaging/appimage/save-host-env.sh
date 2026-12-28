# Inserted at the top of the AppRun hook by build-in-container.sh, before the
# hook and AppRun export the bundled-library variables. lcmd restores these
# for the programs it starts (lcmd-core: platform::host_env); without that, a
# host application started from lcmd (editor, 7-Zip, the terminal shell)
# would load the bundled libraries instead of its own.
LCMD_APPIMAGE_ENV_VARS="LD_LIBRARY_PATH XDG_DATA_DIRS GTK_PATH GSETTINGS_SCHEMA_DIR GIO_MODULE_DIR GIO_LAUNCH_DESKTOP GI_TYPELIB_PATH GTK_EXE_PREFIX GTK_DATA_PREFIX GDK_PIXBUF_MODULE_FILE GDK_PIXBUF_MODULEDIR GDK_BACKEND GTK_THEME"
for _lcmd_name in $LCMD_APPIMAGE_ENV_VARS; do
    if [ -n "${!_lcmd_name+x}" ]; then
        export "LCMD_APPIMAGE_HOST_${_lcmd_name}=${!_lcmd_name}"
    fi
done
export LCMD_APPIMAGE_ENV_VARS
unset _lcmd_name
