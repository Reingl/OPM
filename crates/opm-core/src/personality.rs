use std::fs::File;
use std::io::Read;
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Copy)]
pub enum Event {
    UpdateStarted,
    NewFeatures,
    BugFixes,
    BuildStarted,
    BuildSucceeded,
    BuildFailed,
    DownloadStarted,
    InstallSucceeded,
    InstallFailed,
    RemoveSucceeded,
    DependencyRemoved,
    DeprecatedDependencyRemoved,
    UpgradeSucceeded,
    SelfUpdateCheck,
    SelfUpdateUpToDate,
    SelfUpdateDeclined,
    SelfUpdateRollback,
    SelfUpdateMissingNotes,
}

const UPDATE_STARTED: &[&str] = &[
    "NEW UPDATE FOR ME???",
    "Ouu shii, new features?",
    "WAIT, I'M GETTING AN UPGRADE?",
    "Fresh code? Don't mind if I do.",
    "Somebody cooked a new version!",
    "Time for my character development.",
    "New code just dropped.",
    "Let's get me up to date.",
];

const NEW_FEATURES: &[&str] = &[
    "Ouu, shiny new features.",
    "Look what I can do now.",
    "New tricks unlocked.",
    "More things for me to play with.",
    "Okay, that's actually pretty cool.",
];

const BUG_FIXES: &[&str] = &[
    "Fixing bugs!",
    "Those bugs won't survive this.",
    "Cleaning up my little mistakes.",
    "Squashing bugs. As usual.",
    "A little maintenance never hurt.",
];

const BUILD_STARTED: &[&str] = &[
    "Let's cook.",
    "Time to build something.",
    "Warming up the compiler.",
    "Into the kitchen we go.",
    "Turning source code into something useful.",
];

const BUILD_SUCCEEDED: &[&str] = &[
    "LOOK WHAT WE COOKED.",
    "Built different. Literally.",
    "That went pretty well.",
    "Freshly compiled.",
    "We got ourselves a build!",
];

const BUILD_FAILED: &[&str] = &[
    "Okay, who broke the kitchen?",
    "Well... that didn't go as planned.",
    "The compiler has complaints.",
    "Not my proudest moment.",
    "Let's figure out what went wrong.",
];

const DOWNLOAD_STARTED: &[&str] = &[
    "Let's get that package over here.",
    "Pulling it down.",
    "Incoming files!",
    "Downloading. Hope you brought a checksum.",
    "Fetching the goods.",
];

const INSTALL_SUCCEEDED: &[&str] = &[
    "Welcome aboard!",
    "You're officially installed.",
    "And just like that, you're home.",
    "One more tool in the toolbox.",
    "Enjoy your new toy.",
];

const INSTALL_FAILED: &[&str] = &[
    "That installation fought back.",
    "Well, that was awkward.",
    "Something got in the way.",
    "Installation denied. Let's investigate.",
];

const REMOVE_SUCCEEDED: &[&str] = &[
    "Gone. No hard feelings.",
    "And that's out of here.",
    "Space reclaimed.",
    "Clean break.",
];

const DEPENDENCY_REMOVED: &[&str] = &[
    "One less thing to carry.",
    "Cleaning up after ourselves.",
    "That dependency is out of the picture.",
    "Less baggage. Nice.",
];

const DEPRECATED_REMOVED: &[&str] = &[
    "Yea, we totally don't need ts.",
    "Deprecated? Yeah, you're out.",
    "We have moved on.",
    "Old news. Next.",
    "That dependency had its run.",
    "Time to let the old stuff go.",
];

const UPGRADE_SUCCEEDED: &[&str] = &[
    "AND WE'RE DONE.",
    "Fresh version, fresh start.",
    "Upgrade complete. Looking good.",
    "I'm feeling newer already.",
    "That was a good decision.",
];

const SELF_UPDATE_CHECK: &[&str] = &[
    "Checking upstream for a fresher build.",
    "Asking GitHub if I have a newer version.",
    "Scanning release notes and checksums.",
    "Let's see what's waiting upstream.",
];

const SELF_UPDATE_UP_TO_DATE: &[&str] = &[
    "Already on the latest build. Looking sharp.",
    "Nothing newer upstream. Running clean.",
    "All caught up. No update needed.",
    "Fresh as can be. You're already up to date.",
];

const SELF_UPDATE_DECLINED: &[&str] = &[
    "Fair enough. Nothing was touched.",
    "Update skipped. Staying right where we are.",
    "Got it. Your installation is completely unchanged.",
    "No changes made. Run it again whenever you're ready.",
];

const SELF_UPDATE_ROLLBACK: &[&str] = &[
    "Something went sideways. Restoring the previous binary.",
    "Verification failed. Rolling back cleanly.",
    "Not trusting that replacement. Reverting to safety.",
];

const SELF_UPDATE_MISSING_NOTES: &[&str] = &[
    "No changelog attached, so inspect carefully before continuing.",
    "Release notes are missing. Your call whether to proceed.",
];

fn random_index(len: usize) -> usize {
    if len <= 1 {
        return 0;
    }

    let mut bytes = [0u8; 8];

    if File::open("/dev/urandom")
        .and_then(|mut file| file.read_exact(&mut bytes))
        .is_ok()
    {
        return (u64::from_ne_bytes(bytes) as usize) % len;
    }

    let fallback = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos() as usize;

    fallback % len
}

pub fn line(event: Event) -> &'static str {
    let messages = match event {
        Event::UpdateStarted => UPDATE_STARTED,
        Event::NewFeatures => NEW_FEATURES,
        Event::BugFixes => BUG_FIXES,
        Event::BuildStarted => BUILD_STARTED,
        Event::BuildSucceeded => BUILD_SUCCEEDED,
        Event::BuildFailed => BUILD_FAILED,
        Event::DownloadStarted => DOWNLOAD_STARTED,
        Event::InstallSucceeded => INSTALL_SUCCEEDED,
        Event::InstallFailed => INSTALL_FAILED,
        Event::RemoveSucceeded => REMOVE_SUCCEEDED,
        Event::DependencyRemoved => DEPENDENCY_REMOVED,
        Event::DeprecatedDependencyRemoved => DEPRECATED_REMOVED,
        Event::UpgradeSucceeded => UPGRADE_SUCCEEDED,
        Event::SelfUpdateCheck => SELF_UPDATE_CHECK,
        Event::SelfUpdateUpToDate => SELF_UPDATE_UP_TO_DATE,
        Event::SelfUpdateDeclined => SELF_UPDATE_DECLINED,
        Event::SelfUpdateRollback => SELF_UPDATE_ROLLBACK,
        Event::SelfUpdateMissingNotes => SELF_UPDATE_MISSING_NOTES,
    };

    messages[random_index(messages.len())]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_event_has_a_message() {
        let events = [
            Event::UpdateStarted,
            Event::NewFeatures,
            Event::BugFixes,
            Event::BuildStarted,
            Event::BuildSucceeded,
            Event::BuildFailed,
            Event::DownloadStarted,
            Event::InstallSucceeded,
            Event::InstallFailed,
            Event::RemoveSucceeded,
            Event::DependencyRemoved,
            Event::DeprecatedDependencyRemoved,
            Event::UpgradeSucceeded,
            Event::SelfUpdateCheck,
            Event::SelfUpdateUpToDate,
            Event::SelfUpdateDeclined,
            Event::SelfUpdateRollback,
            Event::SelfUpdateMissingNotes,
        ];

        for event in events {
            assert!(!line(event).is_empty());
        }
    }
}

/// Returns a randomized reaction for a download or installation milestone.
pub fn progress_line(percent: u8) -> &'static str {
    const TEN: &[&str] = &[
        "Alright, we're moving.",
        "Just getting started.",
        "Let's do this.",
    ];

    const THIRTY: &[&str] = &[
        "Picking up the pace.",
        "Things are looking good.",
        "We're getting somewhere.",
    ];

    const FIFTY: &[&str] = &[
        "Halfway cooked.",
        "We're halfway there!",
        "Not bad, not bad.",
    ];

    const SEVENTY: &[&str] = &[
        "Okay, this is cooking.",
        "Almost in the home stretch.",
        "Looking pretty good.",
    ];

    const NINETY: &[&str] = &["SO CLOSE.", "Just a little more.", "Don't stop now."];

    const COMPLETE: &[&str] = &[
        "Transfer complete. Time for the integrity check.",
        "Bytes are here. Let's make sure they're legit.",
        "One last check before we celebrate.",
    ];

    let messages = match percent {
        100.. => COMPLETE,
        90..=99 => NINETY,
        70..=89 => SEVENTY,
        50..=69 => FIFTY,
        30..=49 => THIRTY,
        _ => TEN,
    };

    messages[random_index(messages.len())]
}

#[derive(Debug, Clone, Copy)]
pub enum DownloadResult {
    Success,
    TransferFailed,
    ChecksumRejected,
}

pub fn download_reaction(
    previous_speed: Option<f64>,
    current_speed: f64,
    elapsed_seconds: f64,
    result: DownloadResult,
) -> &'static str {
    const FIRST: &[&str] = &[
        "First run! Let's see what we're working with.",
        "A new download record. Interesting.",
        "Starting the speed records. Let's go.",
    ];

    const FASTER: &[&str] = &[
        "NEW PERSONAL BEST. We're getting good at this.",
        "Okay, we're picking up speed!",
        "Now THAT'S what I'm talking about.",
        "Faster than last time. We take those.",
    ];

    const SLOWER: &[&str] = &[
        "Mission failed. We'll get 'em next time.",
        "Was that file travelling by horse?",
        "We've seen faster days.",
        "The internet really made us work for that one.",
    ];

    const SIMILAR: &[&str] = &[
        "Consistency. I respect that.",
        "Pretty much the same pace as last time.",
        "Steady as ever.",
    ];

    const QUICK: &[&str] = &[
        "That was quick. Barely broke a sweat.",
        "Blink and it's downloaded.",
        "Well, that was easy.",
    ];

    const FAILED: &[&str] = &[
        "Lost connection. We'll regroup.",
        "Download interrupted. We'll get another shot.",
        "Well, that didn't go to plan.",
    ];

    const REJECTED: &[&str] = &[
        "Hold up. These files aren't adding up.",
        "Checksum rejected. I'm not trusting that file.",
        "Something changed along the way. Not installing that.",
    ];

    let messages = match result {
        DownloadResult::TransferFailed => FAILED,
        DownloadResult::ChecksumRejected => REJECTED,
        DownloadResult::Success => {
            if let Some(previous) = previous_speed {
                if current_speed > previous * 1.05 {
                    FASTER
                } else if current_speed < previous * 0.95 {
                    SLOWER
                } else if elapsed_seconds <= 2.0 {
                    QUICK
                } else {
                    SIMILAR
                }
            } else if elapsed_seconds <= 2.0 {
                QUICK
            } else {
                FIRST
            }
        }
    };

    messages[random_index(messages.len())]
}
