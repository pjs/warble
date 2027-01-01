// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! The spell checker of Windows, with the languages and the added words of whoever is signed in.

use std::path::PathBuf;

use windows::System::UserProfile::GlobalizationPreferences;
use windows::Win32::Foundation::S_OK;
use windows::Win32::Globalization::{ISpellChecker, ISpellCheckerFactory, SpellCheckerFactory};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
};
use windows::core::{HSTRING, PWSTR};

/// It stays on the thread that opened it.
pub struct Sys(Vec<ISpellChecker>);

impl Sys {
    pub fn open(_: PathBuf) -> Self {
        Self(all().map_err(|e| log::warn!("no spell check: {e}")).unwrap_or_default())
    }
}

fn all() -> windows::core::Result<Vec<ISpellChecker>> {
    let languages = GlobalizationPreferences::Languages()?;
    // SAFETY: the thread is set up for COM first, and all of this stays on it.
    unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
        let f: ISpellCheckerFactory = CoCreateInstance(&SpellCheckerFactory, None, CLSCTX_INPROC_SERVER)?;
        let known = languages.into_iter().filter(|l| f.IsSupported(l).is_ok_and(|y| y.as_bool()));
        Ok(known.filter_map(|l| f.CreateSpellChecker(&l).ok()).collect())
    }
}

impl super::Checks for Sys {
    fn is_right(&self, word: &str) -> bool {
        let w = HSTRING::from(word);
        // SAFETY: the string outlives the call, and the answer has room for one error.
        let is = |c: &ISpellChecker| unsafe {
            let Ok(errors) = c.Check(&w) else { return true };
            let mut one = None;
            errors.Next(&mut one) != S_OK || one.is_none()
        };
        self.0.is_empty() || self.0.iter().any(is)
    }

    fn hints(&self, word: &str) -> Vec<String> {
        let w = HSTRING::from(word);
        let mut out = vec![];
        for c in &self.0 {
            // SAFETY: as above. Every string that is handed out is given back.
            unsafe {
                let Ok(all) = c.Suggest(&w) else { continue };
                loop {
                    let mut one = [PWSTR::null()];
                    if all.Next(&mut one, None) != S_OK || one[0].is_null() {
                        break;
                    }
                    out.extend(one[0].to_string().ok());
                    CoTaskMemFree(Some(one[0].0.cast()));
                }
            }
        }
        out
    }

    fn add(&mut self, word: &str) {
        if let Some(c) = self.0.first() {
            // SAFETY: the string outlives the call.
            if let Err(e) = unsafe { c.Add(&HSTRING::from(word)) } {
                log::warn!("a word can't be added: {e}");
            }
        }
    }
}
