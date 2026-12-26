import { msg } from "@lingui/core/macro";

export const onboardingMessages = {
  againWindows: msg({ id: "onboarding.againWindows", message: "Reopen from the tray icon or" }),
  againMac: msg({ id: "onboarding.againMac", message: "Reopen from the menu bar or" }),
  tray: msg({ id: "onboarding.tray", message: "Reopen from the tray icon." }),
  menu: msg({ id: "onboarding.menu", message: "Reopen from the menu bar." }),
  hotkey: msg({ id: "onboarding.hotkey", message: "Change shortcut" }),
  choose: msg({ id: "onboarding.choose", message: "Choose a repository to review" }),
  review: msg({ id: "onboarding.review", message: "Open review" }),
  notGit: msg({ id: "onboarding.notGit", message: "Choose a folder inside a Git working tree." }),
  excluded: msg({ id: "onboarding.excluded", message: "This repository is excluded. Restore it in Settings to add it again." }),
  openSettings: msg({ id: "onboarding.openSettings", message: "Open settings" }),
  pickerFailed: msg({ id: "onboarding.pickerFailed", message: "Couldn’t open the folder picker. Paste the path instead." }),
  compactFetch: msg({ id: "onboarding.compactFetch", message: "Reopening one repository fetches from origin automatically." }),
} as const;
