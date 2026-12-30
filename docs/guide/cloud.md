# Cloud storage

lcmd opens Amazon S3 and services compatible with it (MinIO, Backblaze B2,
Wasabi, Cloudflare R2 and others), Azure Blob Storage, Azure Data Lake Storage
and Azure Files. Their buckets, containers and shares appear in a panel like
folders, on Linux and Windows. WebDAV clouds such as Nextcloud are
[network places](network.md).

- [Connecting](#connecting)
- [Signing in](#signing-in)
- [Addresses](#addresses)
- [The account level](#the-account-level)
- [S3 and Azure Blob](#s3-and-azure-blob)
- [Azure Data Lake Storage and Azure Files](#azure-data-lake-storage-and-azure-files)
- [Problems and limits](#problems-and-limits)

## Connecting

Choose **Network > Connect to server…**, or add a saved location in
**Manage network locations…**. Then pick "Amazon S3 (or compatible)", "Azure
Blob Storage", "Azure Data Lake Storage (dfs)" or "Azure Files (file shares)".

| Field | Meaning |
|---|---|
| Bucket (S3), or storage account and container (Azure) | Leave out the bucket or container to open [the whole account](#the-account-level) |
| Folder | Optional |
| **Advanced:** Endpoint | Empty for the provider's own service |
| **Advanced:** Region (S3) | Empty means `us-east-1` |
| **Advanced:** Path-style addressing (S3) | Most S3-compatible servers need it |

Endpoints for some services:

| Service | Endpoint | Region | Path-style |
|---|---|---|---|
| Amazon S3 | (empty) | the bucket's, e.g. `eu-central-1` | off |
| MinIO | `http://127.0.0.1:9000` or `https://minio.example.com` | `us-east-1` (empty) | on |
| Backblaze B2 | `https://s3.us-west-004.backblazeb2.com` | `us-west-004` | off |
| Wasabi | `https://s3.eu-central-1.wasabisys.com` | `eu-central-1` | off |
| Cloudflare R2 | `https://<account-id>.r2.cloudflarestorage.com` | `auto` | on |
| Azurite (emulator) | `http://127.0.0.1:10000/devstoreaccount1` | | |

Plain `http://` endpoints are accepted for local servers and emulators. The
secret is then sent over an unencrypted connection.

## Signing in

| Service | What you enter |
|---|---|
| S3 | Access key ID and secret access key |
| Azure Blob, Data Lake, Files | Account key, or a SAS token (the query string with `sig=`, with or without the leading `?`) |

Under **Credentials** choose:

| Choice | Meaning |
|---|---|
| **Access key** (Connect to server), or **Ask every time** / **Remember secret** (location form) | You type the key |
| **Anonymous (public data)** | No signing, for public S3 buckets and Blob containers. Data Lake and Azure Files have no anonymous access |
| **Use environment** | Credentials of lcmd's environment, as the provider's tools read them: `AWS_ACCESS_KEY_ID`, `AWS_SECRET_ACCESS_KEY`, `AWS_SESSION_TOKEN`, web identity or instance metadata; `AZURE_STORAGE_*` variables or a managed identity. Used only if you choose it for a location |

With **Remember password** (Connect to server) or **Remember secret** (location
form), the secret goes to the system keyring or the encrypted settings, like
other [passwords](network.md#where-passwords-are-kept). Otherwise lcmd asks when
connecting and keeps it in memory only. Secrets never appear in the
configuration file, addresses, the session or error messages. The configuration
holds only the address, endpoint, region, path-style choice and access key ID.
For a connection you did not save, the session holds the address, endpoint,
region, path-style choice and kind of credentials, but no access key ID.

## Addresses

You can type these in the path bar, bookmark them and give them on the command
line:

| Service | Address | Account level |
|---|---|---|
| S3 | `s3://bucket/folder/` | `s3:///` |
| Azure Blob | `azure://account/container/folder/` (also `az://…`) | `azure://account/` |
| Data Lake | `adls://account/filesystem/folder/` | `adls://account/` |
| Azure Files | `azfiles://account/share/folder/` | `azfiles://account/` |

Addresses never contain credentials, ports or queries. An address is opened with
the settings and secret of the saved location that fits it: first the one whose
folder holds the address, then one for its whole account. For S3 and Blob, an
address without a saved location is opened anonymously at the default endpoint.

After a restart, cloud folders in your tabs are connected again with the saved
secret. Locations that ask every time wait until you press **Connect** in the
panel.

Until such a location is connected, nothing reaches it: a copy or another job
to its address fails with "The server of this folder is not connected." Open the
location first and sign in.

A connection you did not save is remembered too, so its tabs go to the same
server. If it used an access key, the panel says **Not connected** until you
press **Connect** and enter the access key ID and secret again.

## The account level

A location without a bucket or container shows the buckets (S3), containers
(Blob), file systems (Data Lake) or shares (Azure Files) as folders. The
credentials must allow listing the account. A key limited to one bucket needs a
location that names that bucket.

- **F7** creates one. S3 names have 3 to 63 lowercase letters, digits, dots and
  hyphens. Azure container names have 3 to 63 lowercase letters, digits and
  single hyphens. Both start and end with a letter or digit.
- **F8** deletes one, after a question. An S3 bucket is emptied first, object by
  object. A bucket with versioning keeps old versions, and S3 then refuses to
  delete it. An Azure container is deleted with its contents, and its name stays
  taken for a while.
- Files cannot be copied or created here, and buckets and containers cannot be
  renamed.

Going up from the root of a bucket or container leads here only if you opened
the account here. S3 addresses have no account name, so only one S3 account at a
time can be opened at this level. A bucket with a location of its own keeps that
location's settings.

## S3 and Azure Blob

These services have **no real folders**. lcmd shows the common start of names up
to `/` as folders. **F7** creates an empty marker object `folder/`, as the S3
console and the Azure portal do. A folder without a marker disappears when its
last file is deleted.

| What you do | What happens |
|---|---|
| Copy or move (**F5**, **F6**) to, from or between buckets | A normal job with progress and Cancel. Uploads above 8 MiB are sent in parts; a cancelled upload leaves an existing object unchanged |
| Rename or move within a bucket | Each object is copied on the server, then the old one is deleted. **Not atomic:** if it fails or you cancel, both copies may remain |
| Delete a folder | Every object in it is deleted; the question counts them first |
| **F3**, Quick View | Only the part shown is downloaded |
| **Enter** or double click | Opens in lcmd's viewer. **Open with** gives another application a temporary copy; copy the file to a local folder to edit it |

The right-click menu of a file has **Open** (the viewer, as with Enter) and
**Open with**. Files and folders have **Rename** and **Delete permanently**
(after a question; greyed out where not allowed).

Size and modification time are shown. There are no permissions, owners, links,
attributes, trash or atomic renames; those commands are greyed out with the
reason.

**Requests.** Your provider may charge for requests and transfer. Listing,
previewing, copying, renaming and deleting all send requests; renaming or
deleting a large folder sends one or more for each object.

## Azure Data Lake Storage and Azure Files

These use their own Azure APIs (never SMB). Data Lake needs a storage account
with a hierarchical namespace and uses
`https://<account>.dfs.core.windows.net`. Azure Files uses
`https://<account>.file.core.windows.net`. You can change the endpoint.

Unlike Blob, they have **real folders**:

- **F7** creates a real folder, which may be empty.
- Rename and move are one atomic step, also for whole folders.
- Deleting a folder deletes it with its contents.

Size, modification time and entity tag are listed. Data Lake also shows owner,
group and POSIX permissions as properties (not editable). Azure Files ignores
upper and lower case in names, forbids `" \ / : | < > * ?`, and supports SMB
shares only, not NFS shares.

Uploads go in pieces of at most 8 MiB (4 MiB for Azure Files) to a temporary
name, and the file is renamed when complete. A cancelled copy removes the partial
file. Copies within one share are streamed through your computer.

## Problems and limits

- Panels showing cloud storage do not see changes made elsewhere. Press
  **Ctrl+R**.
- [Search](search.md) does not search cloud storage.
- A request times out after 120 seconds; temporary errors are retried three
  times. The connection timeout is in Preferences > Network.
- Failed sign-in, a missing bucket or container, a wrong region and network
  errors are each reported as such. A wrong Azure account name shows as a DNS
  error for `<account>.blob.core.windows.net`.
- In Azure Blob accounts with a hierarchical namespace, folders are real folder
  entries, as the portal makes them.
- Connections use classical key exchange, not post-quantum.
