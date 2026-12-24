extern putchard(char);

def print_star(n)
  for i = 1, i < n, 1.0 in
    putchard(42);  # ASCII 42 = '*'

# print 100 '*' characters
print_star(100);
