//! Which CLI versions allow extra accounts, and the folders that instances use.
//!
//! [`account_decision`] is the only place that decides what the evidence allows. It's pure,
//! so a UI, a change and a launch always agree. The folder checks look at the real files,
//! but never change any. Only [`create`] does.

use std::ffi::OsStr;
use std::fs::{self, DirBuilder};
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf, is_separator};

use agent_link::agent::SeparationEvidence;

use crate::driver::{DriverRegistry, Platform};
use crate::id::InstanceId;
use crate::instance::AgentInstanceConfig;

/// Whether extra accounts are allowed. Get one from [`account_decision`], or for one
/// instance from [`AgentInstanceConfig::account_decision`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AccountDecision {
    /// This exact version passed on this platform.
    Tested,
    /// Allowed, because an earlier version passed and this one has no known problem.
    /// **Show a warning** on each account, and before creating one.
    Untested,
    /// Not allowed. See [`allows`](Self::allows) for what still is.
    Blocked(AccountBlock),
}

/// Why extra accounts aren't allowed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum AccountBlock {
    /// No version has passed on this platform, or the agent's config folder can't be
    /// chosen.
    #[error("this agent's accounts haven't been shown to stay separate on this platform")]
    NoEvidence,
    /// The version is missing, isn't just numbers, or is a pre-release. **This can be
    /// temporary, so check the version again before blocking anything.**
    #[error("the installed version can't be read")]
    UnreadableVersion,
    /// It's older than the first version that passed on this platform.
    #[error("the installed version is older than the first one that passed")]
    TooOld,
    /// Accounts are known to share a login in this version, even if it passed.
    #[error("accounts can share a login in the installed version")]
    KnownProblem,
}

/// Something to do with an extra account.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AccountAction {
    /// Find its program, without starting it.
    FindProgram,
    /// Run `--version`.
    CheckVersion,
    /// Create it.
    Create,
    /// Start signing in.
    SignIn,
    /// Check if it's signed in.
    CheckSignIn,
    /// Look up its models.
    ListModels,
    /// Open it in a terminal.
    OpenTerminal,
    /// Use it in an app session.
    StartAppSession,
}

impl AccountDecision {
    /// Whether an extra account can do this now. Finding the program and checking its
    /// version are always allowed, so a fixed version can be noticed.
    ///
    /// This is only about versions. Every process also needs the account's folder to exist.
    pub fn allows(self, action: AccountAction) -> bool {
        matches!(
            action,
            AccountAction::FindProgram | AccountAction::CheckVersion
        ) || !matches!(self, Self::Blocked(_))
    }
}

/// Decides whether extra accounts are allowed, from a profile's
/// [`separation_evidence`](agent_link::agent::AgentProfile::separation_evidence) and the
/// installed CLI's version, such as `1.2.3`. **It never applies to main accounts.**
///
/// - Only passes on this platform count. The lowest version that passed and later ones are
///   allowed, but only versions that passed are [`Tested`](AccountDecision::Tested).
/// - A known problem counts on every platform, and always blocks, even a version that
///   passed.
/// - A version is two or more numbers with dots between them. Missing numbers count as 0,
///   so `2.3` is `2.3.0`. Anything else is unreadable. **That includes pre-releases**,
///   because nothing shows if they have the same problems as their release.
/// - Evidence that can't be read never allows more. A pass counts for nothing. A known
///   problem covers every version on the side that can't be read. If its last version is
///   before its first, it has no end.
pub fn account_decision(
    evidence: &[SeparationEvidence],
    platform: Platform,
    cli_version: Option<&str>,
) -> AccountDecision {
    use AccountDecision::{Blocked, Tested, Untested};

    let passed = evidence.iter().filter_map(|evidence| match evidence {
        SeparationEvidence::Passed {
            cli_version,
            os,
            arch,
            ..
        } if Platform::new(os, arch) == platform => Version::parse(cli_version),
        _ => None,
    });
    let passed: Vec<_> = passed.collect();
    let Some(first) = passed.iter().min() else {
        return Blocked(AccountBlock::NoEvidence);
    };
    let Some(version) = cli_version.and_then(Version::parse) else {
        return Blocked(AccountBlock::UnreadableVersion);
    };
    if evidence.iter().any(|it| is_known_problem(it, &version)) {
        Blocked(AccountBlock::KnownProblem)
    } else if version < *first {
        Blocked(AccountBlock::TooOld)
    } else if passed.contains(&version) {
        Tested
    } else {
        Untested
    }
}

fn is_known_problem(evidence: &SeparationEvidence, version: &Version) -> bool {
    let SeparationEvidence::KnownProblem {
        first_version,
        last_version,
        ..
    } = evidence
    else {
        return false;
    };
    let first = Version::parse(first_version);
    let last = last_version.and_then(Version::parse);
    let last = last.filter(|last| first.as_ref().is_none_or(|first| first <= last));
    first.is_none_or(|first| first <= *version) && last.is_none_or(|last| *version <= last)
}

/// A release's version, as numbers. Zeros at the end are dropped, so that equal versions
/// are equal, and the rest are in order.
#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct Version(Vec<u64>);

/// Whether `text` is a numeric release at or after `first`, or `None` if either isn't one.
pub(crate) fn is_at_least(text: &str, first: &str) -> Option<bool> {
    Some(Version::parse(text)? >= Version::parse(first)?)
}

/// Whether a status value is a numeric release, safe to copy into launch records.
pub(crate) fn is_version(text: &str) -> bool {
    Version::parse(text).is_some()
}

impl Version {
    fn parse(text: &str) -> Option<Self> {
        let numbers = text.split('.').map(|number| {
            // `parse` also allows a `+`.
            let is_number = number.bytes().all(|b| b.is_ascii_digit());
            number.parse().ok().filter(|_| is_number)
        });
        let mut numbers: Vec<u64> = numbers.collect::<Option<_>>()?;
        if numbers.len() < 2 {
            return None;
        }
        while numbers.last() == Some(&0) {
            numbers.pop();
        }
        Some(Self(numbers))
    }
}

impl DriverRegistry {
    /// The [decision](account_decision) for a driver's extra accounts, including new ones.
    /// A driver has no evidence if it's unknown, or if its config folder can't be chosen.
    pub fn account_decision(&self, driver_id: &str, cli_version: Option<&str>) -> AccountDecision {
        let profile = self.profile(driver_id);
        let evidence = profile
            .filter(|profile| profile.config_dir_env().is_some())
            .map_or(&[][..], |profile| profile.separation_evidence());
        account_decision(evidence, self.platform(), cli_version)
    }
}

impl AgentInstanceConfig {
    /// The [decision](account_decision) for this account. **`None` means that it's a
    /// built-in instance, so the rule never blocks it.** `id` is always this instance's ID,
    /// and the version is its own program's.
    pub fn account_decision(
        &self,
        id: &InstanceId,
        drivers: &DriverRegistry,
        cli_version: Option<&str>,
    ) -> Option<AccountDecision> {
        let is_account = id.as_str() != self.driver_id;
        is_account.then(|| drivers.account_decision(&self.driver_id, cli_version))
    }
}

/// What's wrong with a folder. It never holds a path.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum FolderProblem {
    /// The home folder isn't known, so `~` can't be expanded, and nothing can be compared
    /// with it.
    #[error("the home folder isn't known")]
    HomeUnknown,
    /// It isn't an absolute path, or has `..` in it.
    #[error("it must be an absolute path without `..`")]
    NotAbsolute,
    /// It doesn't exist.
    #[error("the folder doesn't exist")]
    Missing,
    /// It isn't a folder.
    #[error("it isn't a folder")]
    NotFolder,
    /// It's a symbolic link.
    #[error("it can't be a link")]
    Link,
    /// It's the home folder.
    #[error("it can't be the home folder")]
    Home,
    /// It's a filesystem root.
    #[error("it can't be a filesystem root")]
    Root,
    /// Another instance of the same driver uses it.
    #[error("another instance of this agent uses the same folder")]
    Shared,
    /// A login folder that every config folder of this driver reads exists, such as
    /// Claude's Anthropic profiles, so this account could use another account's login.
    /// See [`AgentProfile::shared_login_dirs`](agent_link::agent::AgentProfile::shared_login_dirs).
    #[error("a login that every account of this agent would share exists")]
    SharedLogin,
    /// A new account's path, or its ID, is already used. Nothing there was changed.
    #[error("the new account's path is already used")]
    Exists,
    /// The accounts folder is a link, or other users can change or replace it. That also
    /// depends on every folder and link in its path.
    #[error("the accounts folder is a link, or other users can change or replace it")]
    UnsafeRoot,
    /// A new folder didn't get its private permissions. An example is a disk that doesn't
    /// support them.
    #[error("the new account's folder isn't private")]
    NotPrivate,
    /// It can't be checked or created.
    #[error("the folder can't be used")]
    Unavailable,
}

/// Checks a folder that the operator chose. Returns the exact text to save, where only a
/// `~` at the start has been replaced. The caller also checks that it isn't shared.
pub(crate) fn check_chosen(text: &str, home: Option<&Path>) -> Result<String, FolderProblem> {
    let home = home.ok_or(FolderProblem::HomeUnknown)?;
    let text = expand(text, home)?;
    let path = Path::new(&text);
    if !path.is_absolute() || path.components().any(|it| it == Component::ParentDir) {
        return Err(FolderProblem::NotAbsolute);
    }
    let path = without_end(path);
    let about = path
        .symlink_metadata()
        .map_err(|error| match error.kind() {
            ErrorKind::NotFound | ErrorKind::NotADirectory => FolderProblem::Missing,
            _ => FolderProblem::Unavailable,
        })?;
    if about.is_symlink() {
        return Err(FolderProblem::Link);
    }
    if !about.is_dir() {
        return Err(FolderProblem::NotFolder);
    }
    let real = path
        .canonicalize()
        .map_err(|_| FolderProblem::Unavailable)?;
    // Agents only use what's inside. On macOS, `/.nofollow` isn't the root, but
    // `/.nofollow/` is, so this needs the separator at the end.
    let inside = real.join("");
    let root = real.ancestors().last();
    if root.is_some_and(|root| is_same(&inside, root)) {
        return Err(FolderProblem::Root);
    }
    if is_same(&real, &real_path(home)) {
        return Err(FolderProblem::Home);
    }
    Ok(text)
}

/// Main account location before instance settings are applied. Startup files can still
/// select another folder. Relative and unknown locations cannot be compared.
pub(crate) fn default_folder(
    profile: &dyn agent_link::agent::AgentProfile,
    home: Option<&Path>,
    env: impl Fn(&str) -> Option<std::ffi::OsString>,
) -> Option<PathBuf> {
    let home = home.filter(|p| p.is_absolute() && p.to_str().is_some());
    let inherited = env(profile.config_dir_env()?).filter(|value| !value.is_empty());
    let folder = match (inherited, home) {
        (Some(value), home) => match (value.to_str(), home) {
            (Some(text), Some(home)) => expand(text, home).ok()?.into(),
            _ => value.into(),
        },
        (None, home) => {
            let mut folder = home?.to_path_buf();
            folder.extend(profile.default_config_dir()?.split('/'));
            folder
        }
    };
    folder.is_absolute().then_some(folder)
}

/// The profile's shared login folders in `home`. `None` if there are some but `home` isn't
/// known. **Pass only an absolute home**: a relative one would be checked from here but used
/// from the agent's folder. Both callers already refuse any other.
pub(crate) fn shared_login_paths(
    profile: &dyn agent_link::agent::AgentProfile,
    home: Option<&Path>,
) -> Option<Vec<PathBuf>> {
    let shared = profile.shared_login_dirs();
    if shared.is_empty() {
        return Some(Vec::new());
    }
    let home = home?;
    let paths = shared.iter().map(|path| {
        let mut path_in_home = home.to_path_buf();
        path_in_home.extend(path.split('/'));
        path_in_home
    });
    Some(paths.collect())
}

/// Whether a shared login folder exists, as anything, even a broken link. `None` paths
/// mean the home isn't known, so it can't be checked.
pub(crate) fn shared_login(paths: Option<&[PathBuf]>) -> Result<(), FolderProblem> {
    let Some(paths) = paths else {
        return Err(FolderProblem::HomeUnknown);
    };
    for path in paths {
        match path.symlink_metadata() {
            Ok(_) => return Err(FolderProblem::SharedLogin),
            // Nothing can be there, also when a folder on the way is a file.
            Err(error)
                if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {}
            // It can't be read.
            Err(_) => return Err(FolderProblem::Unavailable),
        }
    }
    Ok(())
}

/// Whether `folder` is one of `paths` or inside one, also through links. Creating it would
/// then create that shared login folder.
///
/// What doesn't exist yet keeps the case that was written, so its names are also compared
/// without case, unless the disk is known to tell case apart. Otherwise, on a disk that
/// ignores case, creating `.config/Anthropic/accounts` would create `.config/anthropic`.
/// Only macOS says, so other systems always ignore case here, which can refuse a folder
/// that only differs in case. **Names that a disk treats as the same in other ways, such as
/// another Unicode normalization, aren't recognized.**
pub(crate) fn inside_shared_login(folder: &Path, paths: &[PathBuf]) -> bool {
    let folder = real_path(folder);
    paths.iter().any(|path| {
        let path = real_path(path);
        folder.starts_with(&path) || creates(&folder, &path)
    })
}

/// Whether creating `folder` also creates `other`, as the disk compares names. Both
/// paths come from [`real_path`]. If one existing prefix goes farther than the other,
/// start at the shallower prefix so a missing name can match an existing component
/// in the other path. Two distinct existing prefixes at the same depth stay distinct.
fn creates(folder: &Path, other: &Path) -> bool {
    let (Some(at), Some(other_at)) = (nearest_existing(folder), nearest_existing(other)) else {
        return false;
    };
    let (base, other_base) = if let Some(base) = at.ancestors().find(|base| is_same(base, other_at))
    {
        (base, other_at)
    } else if let Some(base) = other_at.ancestors().find(|base| is_same(at, base)) {
        (at, base)
    } else {
        return false;
    };
    let (Ok(created), Ok(missing)) = (folder.strip_prefix(base), other.strip_prefix(other_base))
    else {
        return false;
    };
    if missing.components().count() > created.components().count() {
        return false;
    }
    let ignores_case = may_ignore_case(base);
    let same_case = |one: &OsStr, other: &OsStr| {
        fold_case(one).is_some_and(|one| Some(one) == fold_case(other))
    };
    let mut names = created.iter().zip(missing.iter());
    names.all(|(one, other)| one == other || (ignores_case && same_case(one, other)))
}

/// The nearest part of a path that exists, even as a broken link.
fn nearest_existing(path: &Path) -> Option<&Path> {
    path.ancestors().find(|it| it.symlink_metadata().is_ok())
}

/// A name with its case removed, or `None` if it isn't Unicode. Upper case first, so that
/// letters such as `ſ` match the ones that their capitals do.
fn fold_case(name: &OsStr) -> Option<String> {
    Some(name.to_str()?.to_uppercase().to_lowercase())
}

/// Whether the disk of an existing folder can ignore case in the names created in it. Only
/// macOS can tell. Elsewhere, some disks ignore case too, so it's assumed.
fn may_ignore_case(folder: &Path) -> bool {
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::ffi::OsStrExt;
        let Ok(path) = std::ffi::CString::new(folder.as_os_str().as_bytes()) else {
            return true;
        };
        // SAFETY: `path` is a NUL-terminated string that lives until the call returns, and
        // `pathconf` only reads it. It returns 1 if case matters, 0 if not, or -1.
        let case_sensitive = unsafe { libc::pathconf(path.as_ptr(), libc::_PC_CASE_SENSITIVE) };
        case_sensitive != 1
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = folder;
        true
    }
}

/// Replaces a `~` at the start, alone or before a separator. Then `~name` isn't absolute,
/// so it's refused later.
pub(crate) fn expand(text: &str, home: &Path) -> Result<String, FolderProblem> {
    let rest = text.strip_prefix('~');
    let Some(rest) = rest.filter(|rest| rest.is_empty() || rest.starts_with(is_separator)) else {
        return Ok(text.to_owned());
    };
    // With a separator at the start, `join` would replace the home folder. On Windows, so
    // would a drive.
    let rest = Path::new(rest.trim_start_matches(is_separator));
    if let Some(Component::Prefix(_)) = rest.components().next() {
        return Err(FolderProblem::NotAbsolute);
    }
    let text = home.join(rest).into_os_string().into_string();
    text.map_err(|_| FolderProblem::HomeUnknown)
}

/// The same path without any `/` or `/.` at the end. **With one, the system follows a
/// link**, even when asked not to.
pub(crate) fn without_end(path: &Path) -> PathBuf {
    path.components().collect()
}

/// Whether a folder is really the same as another one. **Anything can change after a save,
/// such as a link or the main account's default folder**, so this only covers now.
pub(crate) fn is_shared<'a>(folder: &Path, others: impl IntoIterator<Item = &'a Path>) -> bool {
    let folder = real_path(folder);
    let mut others = others.into_iter().map(real_path);
    others.any(|other| is_same(&folder, &other))
}

/// Whether two results of [`real_path`] lead to the same place, even if it's missing.
/// **Never compare only their text, because a folder can have more than one real path.**
/// Examples are a bind mount on Linux, and `/System/Volumes/Data/Users` and `/Users` on
/// macOS. So on Unix, this also compares the folders themselves. Other platforms compare
/// only the text.
fn is_same(one: &Path, other: &Path) -> bool {
    #[cfg(unix)]
    let is_same_place = place(one).is_some_and(|it| place(other) == Some(it));
    #[cfg(not(unix))]
    let is_same_place = false;
    one == other || is_same_place
}

/// The device and inode of the nearest part that exists, and the rest of the path. This
/// doesn't use `canonicalize`, which fails for some paths that work, such as ones in
/// `/.vol` on macOS.
#[cfg(unix)]
fn place(path: &Path) -> Option<(u64, u64, &Path)> {
    use std::os::unix::fs::MetadataExt;

    path.ancestors().find_map(|existing| {
        let about = existing.metadata().ok()?;
        let rest = path.strip_prefix(existing).ok()?;
        Some((about.dev(), about.ino(), rest))
    })
}

/// How many broken links one path can lead through. Some systems allow 40 of any kind.
const MAX_LINKS: usize = 40;

/// Where a path really leads, to compare two of them with [`is_same`]. If some of it
/// doesn't exist or can't be read, the rest is added as it is. **So another instance's
/// broken folder never stops a change.** A broken link is still followed, because its
/// folder could come back, such as when a disk is mounted.
///
/// If the disk ignores case, what exists gets its real case, which has only been tested on
/// macOS. What doesn't exist keeps the case that was written.
pub(crate) fn real_path(path: &Path) -> PathBuf {
    let mut path = path.to_owned();
    for _ in 0..MAX_LINKS {
        // Not recursive, because a long path could overflow the stack.
        let mut existing = path.ancestors().filter_map(|existing| {
            let real = existing.canonicalize().ok()?;
            Some((real, path.strip_prefix(existing).ok()?))
        });
        let Some((real, rest)) = existing.next() else {
            return path;
        };
        let mut missing = rest.components();
        let Some(first) = missing.next() else {
            return real;
        };
        match real.join(first).read_link() {
            // If the link is absolute, `join` uses only the link.
            Ok(target) => path = real.join(target).join(missing.as_path()),
            Err(_) => return real.join(rest),
        }
    }
    // Probably a loop.
    path
}

/// Creates a new account's folder, and the accounts folder if it's missing. Only this user
/// can open either one, and on Unix, [`check_path`] makes sure that other users can't
/// replace them. **On other platforms, they get the permissions of the folder above, and
/// nothing checks them.**
///
/// The new folder's path can't exist, not even as a broken link. If this fails, nothing is
/// left there. **After it works, never remove the folder**, even if the save fails. Another
/// engine can choose it at any time, so no check could show that it's still unused.
pub(crate) fn create(root: &Path, folder: &Path) -> Result<(), FolderProblem> {
    #[cfg(unix)]
    let check_path = |path: &Path| {
        // SAFETY: only reads this process's own user ID.
        check_path(path, unsafe { libc::geteuid() })
    };
    #[cfg(not(unix))]
    let check_path = |_: &Path| Ok(());

    let root = without_end(root);
    // If what's already there isn't safe, nothing is created in it.
    let mut above = root.ancestors().skip(1);
    if let Some(above) = above.find(|path| path.symlink_metadata().is_ok()) {
        check_path(above)?;
    }
    let mut builder = DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder
        .recursive(true)
        .create(&root)
        .map_err(|_| FolderProblem::Unavailable)?;
    // Anyone who can change this folder could replace the new one. Here, a sticky bit isn't
    // enough, because others could still add files.
    if !is_folder(&root, |mode| mode & 0o022 == 0) {
        return Err(FolderProblem::UnsafeRoot);
    }
    // The whole path, because in a folder like `/tmp`, another user could have created a
    // missing one first.
    check_path(&root)?;
    let created = builder.recursive(false).create(folder);
    created.map_err(|error| match error.kind() {
        ErrorKind::AlreadyExists => FolderProblem::Exists,
        _ => FolderProblem::Unavailable,
    })?;
    // The umask can remove permissions, and some disks don't have any.
    if !is_folder(folder, |mode| mode & 0o777 == 0o700) {
        // If it can't be removed, it stays, and that's safe. This never removes a link, or
        // a folder that isn't empty.
        let _ = fs::remove_dir(folder);
        return Err(FolderProblem::NotPrivate);
    }
    Ok(())
}

/// Whether this is a folder and not a link, and its permissions pass. Only Unix checks
/// those.
fn is_folder(path: &Path, has_mode: impl Fn(u32) -> bool) -> bool {
    path.symlink_metadata().is_ok_and(|about| {
        #[cfg(unix)]
        let mode = std::os::unix::fs::MetadataExt::mode(&about);
        #[cfg(not(unix))]
        let mode = 0o700;
        about.is_dir() && has_mode(mode)
    })
}

/// Checks that only `user` and root can change where an existing folder's path leads.
/// Account paths are saved with their links, so **this checks every folder and link that
/// the system goes through**, and not only the real path's folders.
///
/// - Only `user` or root can own them. Any other owner could replace a link in a folder
///   like `/tmp`, or change a folder's permissions.
/// - Others can't write to a folder, unless it has a sticky bit. Then they can add files,
///   but can't rename or remove anyone else's.
///
/// **Access control lists aren't checked.**
#[cfg(unix)]
fn check_path(path: &Path, user: u32) -> Result<(), FolderProblem> {
    use std::os::unix::fs::MetadataExt;

    let mut links = 0;
    let mut paths = vec![without_end(path)];
    while let Some(path) = paths.pop() {
        // The system follows any links earlier in each one, and those come later here.
        for part in path.ancestors() {
            let unavailable = |_| FolderProblem::Unavailable;
            let about = part.symlink_metadata().map_err(unavailable)?;
            let is_safe = if about.is_symlink() {
                links += 1;
                if links > MAX_LINKS {
                    return Err(FolderProblem::Unavailable);
                }
                let target = part.read_link().map_err(unavailable)?;
                // Only a root has no folder above it, and it's never a link. If the target
                // is absolute, `join` uses only the target.
                let above = part.parent().unwrap_or(part);
                paths.push(without_end(&above.join(target)));
                true
            } else if about.is_dir() {
                about.mode() & 0o022 == 0 || about.mode() & 0o1000 != 0
            } else {
                return Err(FolderProblem::Unavailable);
            };
            if !is_safe || ![0, user].contains(&about.uid()) {
                return Err(FolderProblem::UnsafeRoot);
            }
        }
    }
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    /// On Linux, only root can give a folder a second real path, with a bind mount. So this
    /// uses a file with two names, which have the same device and inode too. On macOS,
    /// `tests/mutations/folders.rs` uses real folders.
    #[test]
    fn paths_with_the_same_device_and_inode_lead_to_the_same_place() {
        let is_shared = |one: &Path, other: &Path| {
            let is_shared = is_shared(one, [other]);
            assert_eq!(super::is_shared(other, [one]), is_shared);
            is_shared
        };
        let folder = tempfile::tempdir().unwrap();
        let [one, same, other] = ["one", "same", "other"].map(|name| folder.path().join(name));
        fs::write(&one, "").unwrap();
        fs::hard_link(&one, &same).unwrap();
        fs::write(&other, "").unwrap();
        assert!(is_shared(&one, &same));
        assert!(!is_shared(&one, &other));

        // If the end of a path is missing, that part must be the same too.
        assert!(is_shared(&one.join("a/b"), &same.join("a/b")));
        assert!(!is_shared(&one.join("a/b"), &other.join("a/b")));
        for rest in ["a", "b", "a/c", "c/b", "a/b/c"] {
            let path = same.join(rest);
            assert!(!is_shared(&one.join("a/b"), &path), "{rest}");
        }
        assert!(!is_shared(&one.join("a/b"), &same));

        // Every other folder is compared, wherever the same one is in the list.
        assert!(super::is_shared(&one, [&*other, &*same]));
        assert!(super::is_shared(&one, [&*same, &*other]));

        // A broken link is followed on either side.
        let link = folder.path().join("link");
        std::os::unix::fs::symlink(same.join("a"), &link).unwrap();
        assert!(is_shared(&one.join("a"), &link));
        assert!(!is_shared(&other.join("a"), &link));

        // Each pair has the same inode, but on different devices.
        for (one, other) in [
            ("/proc", "/sys"),
            ("/System/Volumes/Preboot", "/System/Volumes/VM"),
        ] {
            assert!(!is_shared(Path::new(one), Path::new(other)), "{one}");
        }
    }

    /// The tests in `tests/mutations/accounts.rs` cover permissions and links. They can't
    /// create anything that another user owns, so this one checks as another user.
    #[test]
    fn only_this_user_and_root_can_own_anything_in_the_path() {
        // SAFETY: only reads this process's own user ID.
        let user = unsafe { libc::geteuid() };
        let other = user + 1;
        // Root owns these and everything above them, and others can add files to `/tmp`.
        for path in ["/", "/usr", "/tmp"] {
            for user in [user, other] {
                assert_eq!(check_path(Path::new(path), user), Ok(()), "{path}");
            }
        }
        if user == 0 {
            // Then root would own the rest too.
            return;
        }

        // This is what another user could create first, if it were missing.
        let folder = tempfile::tempdir_in("/tmp").unwrap();
        // Whatever the umask is, so that its group can't change it.
        let private = std::os::unix::fs::PermissionsExt::from_mode(0o700);
        fs::set_permissions(folder.path(), private).unwrap();
        let link = folder.path().join("link");
        std::os::unix::fs::symlink("/usr", &link).unwrap();
        // Only the link itself belongs to this user, and not where it is or leads.
        let in_tmp = tempfile::Builder::new()
            .make_in("/tmp", |path| std::os::unix::fs::symlink("/usr", path))
            .unwrap();
        for path in [folder.path(), &link, in_tmp.path()] {
            assert_eq!(check_path(path, user), Ok(()));
            assert_eq!(check_path(path, other), Err(FolderProblem::UnsafeRoot));
        }
    }
}
