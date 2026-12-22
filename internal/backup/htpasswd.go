package backup

import (
	"crypto/rand"
	"crypto/sha512"
	"errors"
	"fmt"
	"math/big"
	"strings"
	"unicode/utf8"
)

const cryptAlphabet = "./0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz"

// SHA512Crypt implements glibc's SHA-512 crypt ("$6$salt$hash", 5000
// rounds), which nginx accepts in auth_basic_user_file on Alpine (musl).
func SHA512Crypt(password, salt string) string {
	if len(salt) > 16 {
		salt = salt[:16]
	}
	key, s := []byte(password), []byte(salt)

	b := sha512.New()
	b.Write(key)
	b.Write(s)
	b.Write(key)
	altResult := b.Sum(nil)

	a := sha512.New()
	a.Write(key)
	a.Write(s)
	cnt := len(key)
	for ; cnt > 64; cnt -= 64 {
		a.Write(altResult)
	}
	a.Write(altResult[:cnt])
	for cnt = len(key); cnt > 0; cnt >>= 1 {
		if cnt&1 != 0 {
			a.Write(altResult)
		} else {
			a.Write(key)
		}
	}
	result := a.Sum(nil)

	dp := sha512.New()
	for i := 0; i < len(key); i++ {
		dp.Write(key)
	}
	pBytes := repeat(dp.Sum(nil), len(key))

	ds := sha512.New()
	for i := 0; i < 16+int(result[0]); i++ {
		ds.Write(s)
	}
	sBytes := repeat(ds.Sum(nil), len(s))

	for i := 0; i < 5000; i++ {
		c := sha512.New()
		if i&1 != 0 {
			c.Write(pBytes)
		} else {
			c.Write(result)
		}
		if i%3 != 0 {
			c.Write(sBytes)
		}
		if i%7 != 0 {
			c.Write(pBytes)
		}
		if i&1 != 0 {
			c.Write(result)
		} else {
			c.Write(pBytes)
		}
		result = c.Sum(nil)
	}

	var out strings.Builder
	out.WriteString("$6$" + salt + "$")
	encode := func(b2, b1, b0 byte, n int) {
		w := uint(b2)<<16 | uint(b1)<<8 | uint(b0)
		for ; n > 0; n-- {
			out.WriteByte(cryptAlphabet[w&0x3f])
			w >>= 6
		}
	}
	order := [][3]int{
		{0, 21, 42}, {22, 43, 1}, {44, 2, 23}, {3, 24, 45}, {25, 46, 4},
		{47, 5, 26}, {6, 27, 48}, {28, 49, 7}, {50, 8, 29}, {9, 30, 51},
		{31, 52, 10}, {53, 11, 32}, {12, 33, 54}, {34, 55, 13}, {56, 14, 35},
		{15, 36, 57}, {37, 58, 16}, {59, 17, 38}, {18, 39, 60}, {40, 61, 19},
		{62, 20, 41},
	}
	for _, o := range order {
		encode(result[o[0]], result[o[1]], result[o[2]], 4)
	}
	encode(0, 0, result[63], 2)
	return out.String()
}

func repeat(digest []byte, n int) []byte {
	out := make([]byte, 0, n)
	for len(out)+len(digest) <= n {
		out = append(out, digest...)
	}
	return append(out, digest[:n-len(out)]...)
}

// RandomString returns n characters from alphabet using crypto/rand.
func RandomString(n int, alphabet string) (string, error) {
	var b strings.Builder
	max := big.NewInt(int64(len(alphabet)))
	for i := 0; i < n; i++ {
		k, err := rand.Int(rand.Reader, max)
		if err != nil {
			return "", err
		}
		b.WriteByte(alphabet[k.Int64()])
	}
	return b.String(), nil
}

// MinPassword and MaxPassword bound the length, in characters, of the
// /admin and /backups passwords. 15 is NIST SP 800-63B's minimum for a
// password that is the only factor.
const (
	MinPassword = 15
	MaxPassword = 128
)

// CheckPassword is the one rule for new /admin and /backups passwords,
// set from the CLI or the web: 15 to 128 characters on one line.
func CheckPassword(pw string) error {
	if n := utf8.RuneCountInString(pw); n < MinPassword || n > MaxPassword {
		return fmt.Errorf("the password must have %d to %d characters (a passphrase of several words is easiest to remember)", MinPassword, MaxPassword)
	}
	if strings.ContainsAny(pw, "\r\n\x00") {
		return errors.New("the password must be on one line")
	}
	return nil
}

// HtpasswdLine returns "user:$6$..." for an nginx user file.
func HtpasswdLine(user, password string) (string, error) {
	if user == "" || strings.ContainsAny(user, ":\n") {
		return "", errors.New("user name must be non-empty and contain no ':'")
	}
	if err := CheckPassword(password); err != nil {
		return "", err
	}
	salt, err := RandomString(16, cryptAlphabet)
	if err != nil {
		return "", err
	}
	return fmt.Sprintf("%s:%s\n", user, SHA512Crypt(password, salt)), nil
}
