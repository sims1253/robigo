# format.c's scientific() scales by powl(10, kp) past its exact table
# (|kp| > 27), and glibc's x87 powl is one ulp off the correctly rounded
# 10^kp at many such kp: each line's digits depend on that bit (robigo:
# ldmath::pow10l's table of the x87 values). The third line's kp is 200,
# whose x87 value differs between processors: GNU R prints it as on the
# AMD Zen 3 the recording was made on (4.8419341387e+211; with one ulp
# more, as the soft port and the correctly rounded value give,
# 4.84193413869e+211).
print(0x1.070de162ca09bp-113, digits = 3)
print(0x1.095d3f27ff06cp518, digits = 15)
print(0x1.268f0899ad33bp703, digits = 12)
print(0x1.27140689bd2d0p866, digits = 14)
print(0x1.3275099fb138ap868, digits = 5)
print(0x1.71950ca3423c6p340, digits = 8)
print(0x1.8dc636bf84402p-746, digits = 11)
print(0x1.984ecc49169ebp866, digits = 14)
print(0x1.98d0ff683ee1dp891, digits = 14)
print(0x1.a30587989e8e4p-626, digits = 8)
print(0x1.a7a6cc6007e12p-912, digits = 11)
print(0x1.a81bb7ceb290cp853, digits = 2)
print(0x1.ad06eb2455315p909, digits = 15)
print(0x1.e70794f65781dp479, digits = 4)
print(0x1.fb61638d6a0cbp-823, digits = 6)
