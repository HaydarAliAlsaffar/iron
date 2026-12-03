// Spike 23 S3: can an ad-hoc app read the Contacts "Me" card? See docs/SPIKES.md section 23.
// Usage: s23c status | s23c read.
// "status" only reads the authorization state: it never shows a prompt.
// "read" asks for access (a real macOS prompt that only Ali should answer when the state is
// "not determined"), then prints which fields the Me card has (never their values).
import Contacts
import Foundation

let store = CNContactStore()
let names = [0: "not determined", 1: "restricted", 2: "denied", 3: "authorized", 4: "limited"]
let st = CNContactStore.authorizationStatus(for: .contacts)
print("contacts status: \(st.rawValue) (\(names[st.rawValue] ?? "?"))")
if CommandLine.arguments.count > 1 && CommandLine.arguments[1] == "read" {
    let done = DispatchSemaphore(value: 0)
    store.requestAccess(for: .contacts) { ok, err in
        print("request access: \(ok) \(err.map { "\($0)" } ?? "")")
        done.signal()
    }
    done.wait()
    let keys = [CNContactGivenNameKey, CNContactFamilyNameKey, CNContactOrganizationNameKey, CNContactPostalAddressesKey, CNContactPhoneNumbersKey, CNContactEmailAddressesKey] as [CNKeyDescriptor]
    do {
        let me = try store.unifiedMeContactWithKeys(toFetch: keys)
        print("me card: given \(!me.givenName.isEmpty), family \(!me.familyName.isEmpty), addresses \(me.postalAddresses.count), phones \(me.phoneNumbers.count), emails \(me.emailAddresses.count)")
    } catch {
        print("me card error: \(error)")
    }
}
