// Host shim of the few android-base string helpers the property_info serializer uses.
#pragma once
#include <string>
#include <vector>
#include <string_view>
#include <algorithm>
namespace android { namespace base {
inline std::vector<std::string> Split(const std::string& s, const std::string& delims) {
  std::vector<std::string> out; size_t base = 0, found;
  while (true) {
    found = s.find_first_of(delims, base);
    out.push_back(s.substr(base, found - base));
    if (found == s.npos) break;
    base = found + 1;
  }
  return out;
}
inline std::string Trim(const std::string& s) {
  size_t b = 0, e = s.size();
  while (b < e && isspace((unsigned char)s[b])) b++;
  while (e > b && isspace((unsigned char)s[e - 1])) e--;
  return s.substr(b, e - b);
}
inline bool StartsWith(const std::string& s, const char* p) { return s.rfind(p, 0) == 0; }
inline std::string Join(const std::vector<std::string>& v, const char* sep) {
  std::string r; for (size_t i = 0; i < v.size(); i++) { if (i) r += sep; r += v[i]; } return r;
}
}}
