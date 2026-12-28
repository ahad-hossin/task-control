//! The scheduled task. It starts the installed copy with administrator rights and without a
//! prompt: at logon, and when the user starts it by hand.
//!
//! The thread that calls this has called `CoInitializeEx`.

use windows::core::{Error, Result, BSTR};
use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, E_ACCESSDENIED, E_FAIL};
use windows::Win32::Security::{DACL_SECURITY_INFORMATION, OWNER_SECURITY_INFORMATION};
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
use windows::Win32::System::TaskScheduler::{
    IRegisteredTask, ITaskFolder, ITaskService, TaskScheduler, TASK_CREATE,
    TASK_DONT_ADD_PRINCIPAL_ACE, TASK_LOGON_INTERACTIVE_TOKEN, TASK_UPDATE,
};
use windows::Win32::System::Variant::VARIANT;

use super::{name, DIR, EXE};
use crate::single::{user_sid, Sd};

pub(super) const NAME: &str = name!("Task Control", "");

pub struct State {
    pub at_logon: bool,
}

/// `None`: there is no task. A task of that name that we did not make is an error.
pub fn state() -> Result<Option<State>> {
    Ok(xml()?.map(|(xml, enabled)| State {
        at_logon: enabled && trigger_on(&xml),
    }))
}

/// Makes the task, or replaces our own.
pub fn register(at_logon: bool) -> Result<()> {
    register_xml(&task_xml(&user_sid()?, at_logon))
}

/// Starts the program and does not wait for it. The user's normal programs may do this too.
pub fn run() -> Result<()> {
    let task = find(&root()?)?.ok_or(ERROR_FILE_NOT_FOUND)?;
    // SAFETY: a COM call. The task takes no arguments, so none are given.
    unsafe { task.Run(&VARIANT::default()) }.map(drop)
}

/// Already gone is fine.
pub fn remove() -> Result<()> {
    let root = root()?;
    if own(&root)?.is_some() {
        // SAFETY: a COM call.
        unsafe { root.DeleteTask(&NAME.into(), 0)? };
    }
    Ok(())
}

pub(crate) fn service() -> Result<ITaskService> {
    let none = VARIANT::default();
    // SAFETY: COM calls; empty values mean this PC and this user.
    unsafe {
        let s: ITaskService = CoCreateInstance(&TaskScheduler, None, CLSCTX_INPROC_SERVER)?;
        s.Connect(&none, &none, &none, &none)?;
        Ok(s)
    }
}

/// The text of our task, for `register_xml`, and whether the task as a whole is switched on.
pub(super) fn xml() -> Result<Option<(String, bool)>> {
    let Some(task) = own(&root()?)? else {
        return Ok(None);
    };
    // SAFETY: COM calls.
    unsafe {
        Ok(Some((
            String::from_utf16_lossy(&task.Xml()?),
            task.Enabled()?.as_bool(),
        )))
    }
}

pub(super) fn register_xml(xml: &str) -> Result<()> {
    let root = root()?;
    // Everyone may make tasks in this folder. The owner of a task can always change it, so taking
    // over another one would hand our administrator rights to whoever made it.
    let how = match own(&root)? {
        Some(_) => TASK_UPDATE,
        None => TASK_CREATE, // fails if someone was faster
    };
    let (none, rights) = (VARIANT::default(), VARIANT::from(rights()?.as_str()));
    // SAFETY: COM calls.
    unsafe {
        let task = root.RegisterTask(
            &NAME.into(),
            &xml.into(),
            // Otherwise Windows adds a rule of its own and does not keep ours apart from the folder's.
            how.0 | TASK_DONT_ADD_PRINCIPAL_ACE.0,
            &none,
            &none,
            TASK_LOGON_INTERACTIVE_TOKEN,
            &rights,
        )?;
        if !is_ours(&task) {
            let _ = root.DeleteTask(&NAME.into(), 0);
            return Err(Error::new(
                E_FAIL,
                t!("Windows did not keep the rights of the task."),
            ));
        }
    }
    Ok(())
}

fn root() -> Result<ITaskFolder> {
    // SAFETY: a COM call.
    unsafe { service()?.GetFolder(&BSTR::from(r"\")) }
}

fn find(root: &ITaskFolder) -> Result<Option<IRegisteredTask>> {
    // SAFETY: a COM call.
    match unsafe { root.GetTask(&NAME.into()) } {
        Ok(task) => Ok(Some(task)),
        Err(e) if e.code() == ERROR_FILE_NOT_FOUND.to_hresult() => Ok(None),
        Err(e) => Err(e),
    }
}

fn own(root: &ITaskFolder) -> Result<Option<IRegisteredTask>> {
    let task = find(root)?;
    if task.as_ref().is_some_and(|t| !is_ours(t)) {
        let text = tf!("The scheduled task \"{name}\" was not made by Task Control. Delete it in Task Scheduler and try again.", name = NAME);
        return Err(Error::new(E_ACCESSDENIED, text));
    }
    Ok(task)
}

/// Owner and rights are the ones we give. No normal program can make such a task.
fn is_ours(task: &IRegisteredTask) -> bool {
    let what = OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION;
    // SAFETY: a COM call.
    let Ok(sddl) = (unsafe { task.GetSecurityDescriptor(what.0 as i32) }) else {
        return false;
    };
    let is = Sd::parse(&String::from_utf16_lossy(&sddl)).and_then(|sd| sd.describe());
    let want = rights().ok().and_then(|r| Sd::parse(&r)?.describe());
    is.is_some() && is == want
}

/// Administrators and SYSTEM change the task, this user reads and runs it.
fn rights() -> Result<String> {
    Ok(format!(
        "O:BAD:P(A;;FA;;;BA)(A;;FA;;;SY)(A;;FRFX;;;{})",
        user_sid()?
    ))
}

/// Whoever may run the task could pass arguments to it, so its action has none and names none.
/// Windows' own restart covers only a start that failed; after a crash, see `app::on_crash`.
fn task_xml(sid: &str, at_logon: bool) -> String {
    // lang: no
    format!(
        r#"<Task version="1.4" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
<RegistrationInfo><Author>Task Control</Author><Description>Starts Task Control with administrator rights, without a prompt.</Description></RegistrationInfo>
<Triggers><LogonTrigger><Enabled>{at_logon}</Enabled><UserId>{sid}</UserId></LogonTrigger></Triggers>
<Principals><Principal id="User"><UserId>{sid}</UserId><LogonType>InteractiveToken</LogonType><RunLevel>HighestAvailable</RunLevel></Principal></Principals>
<Settings><MultipleInstancesPolicy>Parallel</MultipleInstancesPolicy><DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries><StopIfGoingOnBatteries>false</StopIfGoingOnBatteries><ExecutionTimeLimit>PT0S</ExecutionTimeLimit><Priority>4</Priority><RestartOnFailure><Interval>PT1M</Interval><Count>3</Count></RestartOnFailure></Settings>
<Actions Context="User"><Exec><Command>{EXE}</Command><WorkingDirectory>{DIR}</WorkingDirectory></Exec></Actions>
</Task>"#
    )
}

fn trigger_on(xml: &str) -> bool {
    let trigger = xml.split("<LogonTrigger").nth(1);
    let trigger = trigger.and_then(|t| t.split("</LogonTrigger>").next());
    // Windows leaves out what has its normal value.
    trigger.is_some_and(|t| !t.contains("<Enabled>false</Enabled>"))
}

#[cfg(test)]
pub(super) mod tests {
    use windows::Win32::System::TaskScheduler::TASK_CREATE_OR_UPDATE;

    use super::*;

    /// Whoever made it.
    pub fn delete_any(name: &str) -> Result<()> {
        unsafe { root()?.DeleteTask(&name.into(), 0) }
    }

    /// With the rights that Windows gives a new task.
    pub fn make(name: &str, xml: &str) -> Result<()> {
        let none = VARIANT::default();
        let (name, xml) = (name.into(), xml.into());
        let kind = TASK_LOGON_INTERACTIVE_TOKEN;
        unsafe { root()?.RegisterTask(&name, &xml, TASK_CREATE.0, &none, &none, kind, &none) }
            .map(drop)
    }

    /// What a normal program may register: no start at logon and no administrator rights.
    pub fn normal_xml() -> String {
        let xml =
            task_xml(&user_sid().unwrap(), false).replace("HighestAvailable", "LeastPrivilege");
        let (head, rest) = xml.split_once("<Triggers>").unwrap();
        format!("{head}{}", rest.split_once("</Triggers>").unwrap().1)
    }

    /// `denied` is given the result of each way to change the task.
    pub fn try_to_change(denied: impl Fn(Result<()>)) {
        let root = root().unwrap();
        let task = find(&root).unwrap().unwrap();
        assert!(is_ours(&task));
        let (none, bad) = (VARIANT::default(), task_xml(&user_sid().unwrap(), true));
        let all = format!("D:(A;;FA;;;{})", user_sid().unwrap());
        for how in [TASK_CREATE, TASK_UPDATE, TASK_CREATE_OR_UPDATE] {
            let (name, xml, kind) = (NAME.into(), (&*bad).into(), TASK_LOGON_INTERACTIVE_TOKEN);
            let made = unsafe { root.RegisterTask(&name, &xml, how.0, &none, &none, kind, &none) };
            println!("register {}: {:?}", how.0, made.as_ref().err());
            assert!(made.is_err());
        }
        denied(unsafe { root.DeleteTask(&NAME.into(), 0) });
        denied(unsafe { task.SetEnabled(false.into()) });
        denied(unsafe { task.SetSecurityDescriptor(&all.as_str().into(), 0) });
        // Allowed to whoever may run it, but finds nothing: see `start_apart`.
        println!("stop: {:?}", unsafe { task.Stop(0) });
    }

    #[test]
    fn the_task_passes_no_arguments() {
        for on in [true, false] {
            let xml = task_xml("S-1-5-21-1-2-3-1001", on);
            assert!(!xml.contains("$(") && !xml.contains("<Arguments"), "{xml}");
            assert_eq!(xml.matches(&format!("<Command>{EXE}</Command>")).count(), 1);
            assert_eq!(trigger_on(&xml), on);
        }
        assert!(!trigger_on("<Triggers />"));
        assert!(trigger_on(
            "<LogonTrigger><UserId>x</UserId></LogonTrigger>"
        ));
    }
}
