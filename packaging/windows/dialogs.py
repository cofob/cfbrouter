"""Add native Windows Installer dialogs. wixl has no UI element support."""

import subprocess
from pathlib import Path


def table(name, columns, types, keys, rows):
    # Windows Installer database import format. The first three lines are schema.
    lines = [columns.split(), types.split(), [name, *keys.split()], *rows]
    path = Path(f"{name}.idt")
    path.write_text(
        "".join("\t".join(map(str, row)) + "\r\n" for row in lines),
        encoding="ascii",
    )
    subprocess.run(["msibuild", "cfbrouter.msi", "-i", path], check=True)


def insert(name, columns, values):
    fields = ", ".join(f"`{key}`" for key in columns.split())
    query = f"INSERT INTO `{name}` ({fields}) VALUES ({values})"
    subprocess.run(["msibuild", "cfbrouter.msi", "-q", query], check=True)


dialogs = []
controls = []
events = []


def dialog(name, heading, body, first, default, cancel, *, modal=True):
    dialogs.append(
        (
            name,
            50,
            50,
            320,
            166,
            7 if modal else 1,
            "cfbrouter Setup",
            first,
            default,
            cancel,
        )
    )
    controls.extend(
        [
            (name, "Logo", "Icon", 14, 14, 30, 30, 1, "", "AppIcon", "", ""),
            (
                name,
                "Heading",
                "Text",
                53,
                19,
                255,
                24,
                3,
                "",
                "{\\Heading}" + heading,
                "",
                "",
            ),
            (name, "Body", "Text", 16, 54, 288, 45, 3, "", body, "", ""),
            (name, "Line", "Line", 0, 130, 320, 1, 3, "", "", "", ""),
        ]
    )


def button(page, name, x, label, tab_next, result):
    controls.append(
        (page, name, "PushButton", x, 139, 66, 19, 3, "", label, tab_next, "")
    )
    events.append((page, name, "EndDialog", result, "1", 2))


dialog(
    "ConfirmInstall",
    "Install cfbrouter?",
    "Setup will install the desktop app and local agent for your Windows account. "
    "You can open cfbrouter from the Start menu.",
    "Install",
    "Install",
    "Cancel",
)
controls.append(
    (
        "ConfirmInstall",
        "Location",
        "Text",
        16,
        99,
        288,
        25,
        3,
        "",
        "[INSTALLFOLDER]",
        "",
        "",
    )
)
button("ConfirmInstall", "Install", 166, "&Install", "Cancel", "Return")
button("ConfirmInstall", "Cancel", 238, "Cancel", "Install", "Exit")

dialog(
    "ConfirmRepair",
    "Repair cfbrouter?",
    "cfbrouter is already installed. Repair restores the application files and the Start menu shortcut.",
    "Repair",
    "Repair",
    "Cancel",
)
button("ConfirmRepair", "Repair", 166, "&Repair", "Cancel", "Return")
events.append(("ConfirmRepair", "Repair", "Reinstall", "ALL", "1", 1))
button("ConfirmRepair", "Cancel", 238, "Cancel", "Repair", "Exit")

dialog(
    "Progress",
    "Setting up cfbrouter",
    "Please wait while Windows updates your installation.",
    "Cancel",
    "",
    "Cancel",
    modal=False,
)
controls.append(("Progress", "Bar", "ProgressBar", 16, 93, 288, 12, 1, "", "", "", ""))
button("Progress", "Cancel", 238, "Cancel", "Cancel", "Exit")

dialog(
    "Complete",
    "cfbrouter is ready",
    "Open cfbrouter to connect your PC and choose local models.",
    "Finish",
    "Finish",
    "Finish",
)
controls.append(
    (
        "Complete",
        "OpenApp",
        "CheckBox",
        16,
        99,
        288,
        17,
        3,
        "OpenAfterSetup",
        "&Launch cfbrouter",
        "Finish",
        "",
    )
)
button("Complete", "Finish", 238, "&Finish", "OpenApp", "Return")
events.append(("Complete", "Finish", "DoAction", "StartDesktop", "OpenAfterSetup", 1))

# Windows Installer needs an error dialog to initialize full UI. It chooses
# which buttons to display and lays them out according to the message type.
dialogs.append(
    ("SetupError", 50, 50, 320, 130, 65539, "cfbrouter Setup", "ErrorText", "", "")
)
controls.append(("SetupError", "ErrorText", "Text", 15, 15, 290, 76, 3, "", "", "", ""))
for outcome in ("Abort", "Cancel", "Ignore", "No", "Ok", "Retry", "Yes"):
    controls.append(
        ("SetupError", outcome, "PushButton", 125, 100, 70, 18, 3, "", outcome, "", "")
    )
    events.append(("SetupError", outcome, "EndDialog", "Error" + outcome, "1", 1))

# Seed dialog identifiers before IDT import. libmsi can assign reused string
# IDs out of order during import, which Windows rejects with error 2211.
insert("Property", "Property Value", "'ErrorDialog', 'SetupError'")
insert("Property", "Property Value", "'DefaultUIFont', 'Normal'")
insert("Property", "Property Value", "'OpenAfterSetup', '1'")
# Synchronous, per-user helper. Run before validation and removal of the old MSI.
insert("CustomAction", "Action Type Source Target", "'CloseDesktop', 2, 'CloseHelper', '[UILevel]'")
insert("InstallExecuteSequence", "Action Condition Sequence", "'CloseDesktop', 'NOT UPGRADINGPRODUCTCODE', 1390")
# Type 18 runs the installed executable. Async + Continue lets setup exit immediately.
insert("CustomAction", "Action Type Source", "'StartDesktop', 210, 'DesktopExe'")
for action, condition, sequence in [
    ("ConfirmInstall", "NOT Installed", 1250),
    ("ConfirmRepair", "Installed AND NOT REMOVE AND NOT REINSTALL", 1251),
    ("Progress", "1", 1280),
    ("Complete", "NOT REMOVE", -1),
]:
    insert(
        "InstallUISequence",
        "Action Condition Sequence",
        f"'{action}', 'UILevel = 5 AND ({condition})', {sequence}",
    )

table(
    "Dialog",
    "Dialog HCentering VCentering Width Height Attributes Title Control_First Control_Default Control_Cancel",
    "s72 i2 i2 i2 i2 I4 L128 s50 S50 S50",
    "Dialog",
    dialogs,
)
table(
    "Control",
    "Dialog_ Control Type X Y Width Height Attributes Property Text Control_Next Help",
    "s72 s50 s20 i2 i2 i2 i2 I4 S72 L0 S50 L50",
    "Dialog_ Control",
    controls,
)
table(
    "ControlEvent",
    "Dialog_ Control_ Event Argument Condition Ordering",
    "s72 s50 s50 s255 S255 I2",
    "Dialog_ Control_ Event Argument Condition",
    events,
)
table(
    "EventMapping",
    "Dialog_ Control_ Event Attribute",
    "s72 s50 s50 s50",
    "Dialog_ Control_ Event",
    [("Progress", "Bar", "SetProgress", "Progress")],
)
table("CheckBox", "Property Value", "s72 S64", "Property", [("OpenAfterSetup", "1")])
table(
    "TextStyle",
    "TextStyle FaceName Size Color StyleBits",
    "s72 s32 i2 I4 I2",
    "TextStyle",
    [("Normal", "Segoe UI", 9, "", 0), ("Heading", "Segoe UI", 13, "", 1)],
)
