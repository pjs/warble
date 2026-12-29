// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

// The lock in front of the identity. CryptoKit is the only way to a Secure Enclave key that works for every app, and it
// can only be used from Swift.

import CryptoKit
import Foundation
import LocalAuthentication

/// The other key's public half comes first, then what the Secure Enclave needs to find its own key again.
private let publicSize = 65

private func key(from secret: SharedSecret) -> SymmetricKey {
    secret.hkdfDerivedSymmetricKey(
        using: SHA256.self, salt: Data(), sharedInfo: Data("warble mac lock".utf8), outputByteCount: 32)
}

private func copy(_ key: SymmetricKey, to out: UnsafeMutablePointer<UInt8>) {
    key.withUnsafeBytes { out.update(from: $0.bindMemory(to: UInt8.self).baseAddress!, count: 32) }
}

/// Makes a key. Writes what has to be kept to `blob` and returns its size, or 0 when this Mac can't do it.
@_cdecl("warble_lock_make")
public func make(_ blob: UnsafeMutablePointer<UInt8>, _ room: Int, _ out: UnsafeMutablePointer<UInt8>) -> Int {
    guard SecureEnclave.isAvailable,
        let access = SecAccessControlCreateWithFlags(
            nil, kSecAttrAccessibleWhenUnlockedThisDeviceOnly, [.privateKeyUsage, .userPresence], nil),
        let mine = try? SecureEnclave.P256.KeyAgreement.PrivateKey(accessControl: access)
    else { return 0 }
    // This key is forgotten right away. Only the Secure Enclave can work out the secret again.
    let other = P256.KeyAgreement.PrivateKey()
    guard let secret = try? other.sharedSecretFromKeyAgreement(with: mine.publicKey) else { return 0 }
    let kept = other.publicKey.x963Representation + mine.dataRepresentation
    guard kept.count <= room else { return 0 }
    kept.copyBytes(to: blob, count: kept.count)
    copy(key(from: secret), to: out)
    return kept.count
}

/// Asks for Touch ID or the password, and writes the key.
@_cdecl("warble_lock_open")
public func open(
    _ blob: UnsafePointer<UInt8>, _ size: Int, _ why: UnsafePointer<CChar>, _ out: UnsafeMutablePointer<UInt8>
) -> Bool {
    guard size > publicSize else { return false }
    let kept = Data(bytes: blob, count: size)
    let context = LAContext()
    context.localizedReason = String(cString: why)
    guard let other = try? P256.KeyAgreement.PublicKey(x963Representation: kept.prefix(publicSize)),
        let mine = try? SecureEnclave.P256.KeyAgreement.PrivateKey(
            dataRepresentation: Data(kept.dropFirst(publicSize)), authenticationContext: context),
        let secret = try? mine.sharedSecretFromKeyAgreement(with: other)
    else { return false }
    copy(key(from: secret), to: out)
    return true
}
