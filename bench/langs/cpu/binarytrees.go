// binary-trees (Benchmarks Game): see binarytrees.rn. One goroutine, as in
// the other languages.
package main

import "fmt"

type Node struct{ left, right *Node }

func (n *Node) check() int64 {
	total := int64(1)
	if n.left != nil {
		total += n.left.check()
	}
	if n.right != nil {
		total += n.right.check()
	}
	return total
}

func make_(depth int64) *Node {
	if depth == 0 {
		return &Node{}
	}
	return &Node{make_(depth - 1), make_(depth - 1)}
}

func main() {
	maxDepth := int64(18)
	stretch := maxDepth + 1
	fmt.Printf("stretch tree of depth %d check: %d\n", stretch, make_(stretch).check())
	longLived := make_(maxDepth)
	for d := int64(4); d <= maxDepth; d += 2 {
		iterations := int64(1) << (maxDepth - d + 4)
		check := int64(0)
		for i := int64(0); i < iterations; i++ {
			check += make_(d).check()
		}
		fmt.Printf("%d trees of depth %d check: %d\n", iterations, d, check)
	}
	fmt.Printf("long lived tree of depth %d check: %d\n", maxDepth, longLived.check())
}
